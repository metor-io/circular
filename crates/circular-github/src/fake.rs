//! A fake GitHub for tests (D72): a wiremock server answering sync's GraphQL operations from a
//! small in-memory model that tests change through methods named after what users do on GitHub.
//!
//! Lookups follow GitHub's rules as far as sync depends on them: a deleted node reads as null,
//! a node of another type as `{"__typename": ..}` alone, and `items` omits archived items.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, Duration, NaiveDate, Utc};
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::{Value, json};
use url::Url;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use crate::webhook::WebhookSecret;
use crate::{AppCredentials, GitHub};

/// The test App's id.
pub const APP_ID: u64 = 4242;
/// The installation every fake org has.
pub const INSTALLATION: u64 = 77;
/// The test webhook secret.
pub const WEBHOOK_SECRET: &str = "circular-test-secret";
const KEY: &[u8] = include_bytes!("../tests/fixtures/test-app-key.pem");

/// A running fake GitHub.
pub struct FakeGitHub {
    server: MockServer,
    state: Arc<Mutex<State>>,
}

/// What an item holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    Issue(String),
    PullRequest,
    Draft,
}

#[derive(Default)]
struct State {
    seq: u64,
    clock: Option<DateTime<Utc>>,
    page_size: usize,
    repos: BTreeMap<String, Repo>,
    users: BTreeMap<String, Value>,
    issues: BTreeMap<String, Issue>,
    comments: BTreeMap<String, Comment>,
    projects: BTreeMap<String, Project>,
    items: BTreeMap<String, Item>,
    calls: HashMap<String, usize>,
    teams: BTreeMap<String, Team>,
    oauth: OAuth,
}

struct Team {
    org: String,
    slug: String,
    members: Vec<String>,
}

/// The fake's OAuth server: codes, live tokens and their users.
#[derive(Default)]
struct OAuth {
    /// Code to (user, S256 challenge).
    codes: HashMap<String, (String, String)>,
    access: HashMap<String, String>,
    refresh: HashMap<String, String>,
    /// `expires_in` for new access tokens; `None` issues tokens that don't expire.
    lifetime: Option<i64>,
}

struct Repo {
    owner: String,
    name: String,
    private: bool,
    archived: bool,
    labels: BTreeMap<String, Value>,
    milestones: BTreeMap<String, Value>,
}

struct Issue {
    repo: String,
    number: u64,
    title: String,
    body: String,
    closed: Option<String>,
    author: Option<String>,
    assignees: Vec<String>,
    labels: Vec<String>,
    milestone: Option<String>,
    parent: Option<String>,
    sub_issues: Vec<String>,
    blocked_by: Vec<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    closed_at: Option<DateTime<Utc>>,
}

struct Comment {
    issue: String,
    body: String,
    author: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

struct Project {
    owner: String,
    number: u64,
    title: String,
    fields: Vec<Value>,
    /// Item ids in board order.
    order: Vec<String>,
}

struct Item {
    project: String,
    content: Content,
    archived: bool,
    updated_at: DateTime<Utc>,
    /// Field id to an `ItemFull` field value.
    values: BTreeMap<String, Value>,
}

impl FakeGitHub {
    /// Starts a fake with no data.
    pub async fn start() -> Self {
        let server = MockServer::start().await;
        let state = Arc::new(Mutex::new(State {
            page_size: 100,
            oauth: OAuth {
                lifetime: Some(8 * 3600),
                ..OAuth::default()
            },
            ..State::default()
        }));
        Mock::given(method("POST"))
            .and(path_regex(r"^/app/installations/\d+/access_tokens$"))
            .respond_with(Tokens)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/login/oauth/access_token"))
            .respond_with(OAuthToken(state.clone()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(
                r"^/(user|users/[^/]+|orgs/[^/]+/installation|orgs/[^/]+/teams/[^/]+/memberships/[^/]+)$",
            ))
            .respond_with(Rest(state.clone()))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(GraphQl(state.clone()))
            .mount(&server)
            .await;
        Self { server, state }
    }

    /// The API root to configure as `api_url`.
    pub fn url(&self) -> Url {
        self.server.uri().parse().expect("wiremock URL")
    }

    /// The wiremock server, to mount REST mocks on.
    pub fn server(&self) -> &MockServer {
        &self.server
    }

    /// A client for this fake, as the test App, with retries kept fast.
    pub fn client(&self) -> GitHub {
        let creds = AppCredentials::from_pem(APP_ID, KEY).expect("test key");
        GitHub::new(self.url(), creds)
            .expect("client")
            .with_max_wait(std::time::Duration::from_millis(5))
    }

    /// The test webhook secret.
    pub fn secret() -> WebhookSecret {
        WebhookSecret::new(WEBHOOK_SECRET)
    }

    /// Headers and body of a signed delivery, as GitHub would send it.
    pub fn delivery(id: &str, event: &str, payload: &Value) -> (HeaderMap, Vec<u8>) {
        let body = payload.to_string().into_bytes();
        let mut h = HeaderMap::new();
        let v = |s: &str| HeaderValue::from_str(s).expect("header value");
        h.insert("x-github-delivery", v(id));
        h.insert("x-github-event", v(event));
        h.insert("x-hub-signature-256", v(&Self::secret().sign(&body)));
        (h, body)
    }

    /// Answers with pages of at most `n` nodes, to exercise paging.
    pub fn set_page_size(&self, n: usize) {
        self.lock().page_size = n.max(1);
    }

    /// How many times the GraphQL operation `name` was called.
    pub fn calls(&self, name: &str) -> usize {
        self.lock().calls.get(name).copied().unwrap_or(0)
    }

    /// Forgets the call counts.
    pub fn reset_calls(&self) {
        self.lock().calls.clear();
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("fake lock")
    }

    // --- Repos and users ---------------------------------------------------------------------

    /// Adds a repository and returns its id.
    pub fn add_repo(&self, owner: &str, name: &str) -> String {
        let mut s = self.lock();
        let id = s.next_id("R");
        s.repos.insert(
            id.clone(),
            Repo {
                owner: owner.into(),
                name: name.into(),
                private: false,
                archived: false,
                labels: BTreeMap::new(),
                milestones: BTreeMap::new(),
            },
        );
        id
    }

    /// Renames or transfers a repository.
    pub fn rename_repo(&self, repo: &str, owner: &str, name: &str) {
        let mut s = self.lock();
        let r = s.repos.get_mut(repo).expect("repo");
        r.owner = owner.into();
        r.name = name.into();
    }

    /// Adds a user and returns its id.
    pub fn add_user(&self, login: &str) -> String {
        let mut s = self.lock();
        let id = s.next_id("U");
        let user = json!({"id": id, "login": login, "name": null,
            "avatarUrl": format!("https://avatars.example/{login}")});
        s.users.insert(id.clone(), user);
        id
    }

    /// Adds a team to an org and returns its id.
    pub fn add_team(&self, org: &str, slug: &str) -> String {
        let mut s = self.lock();
        let id = s.next_id("T");
        s.teams.insert(
            id.clone(),
            Team {
                org: org.into(),
                slug: slug.into(),
                members: Vec::new(),
            },
        );
        id
    }

    pub fn add_team_member(&self, team: &str, user: &str) {
        let mut s = self.lock();
        let t = s.teams.get_mut(team).expect("team");
        if !t.members.iter().any(|m| m == user) {
            t.members.push(user.into());
        }
    }

    pub fn remove_team_member(&self, team: &str, user: &str) {
        let mut s = self.lock();
        s.teams
            .get_mut(team)
            .expect("team")
            .members
            .retain(|m| m != user);
    }

    pub fn delete_team(&self, team: &str) {
        self.lock().teams.remove(team);
    }

    /// Plays the user approving sign-in at `authorize_url` and returns the code GitHub would
    /// send to the callback.
    pub fn authorize(&self, user: &str, authorize_url: &Url) -> String {
        let challenge = authorize_url
            .query_pairs()
            .find(|(k, _)| k == "code_challenge")
            .map(|(_, v)| v.into_owned())
            .expect("authorize URL without a challenge");
        let mut s = self.lock();
        let code = format!("code_{}", s.next_hex());
        s.oauth.codes.insert(code.clone(), (user.into(), challenge));
        code
    }

    /// Sets `expires_in` for access tokens issued from now on; `None` issues tokens that don't
    /// expire.
    pub fn set_token_lifetime(&self, seconds: Option<i64>) {
        self.lock().oauth.lifetime = seconds;
    }

    /// Plays the user revoking the App: every token they hold stops working.
    pub fn revoke(&self, user: &str) {
        let mut s = self.lock();
        s.oauth.access.retain(|_, u| u != user);
        s.oauth.refresh.retain(|_, u| u != user);
    }

    /// Whether `token` is a live access token.
    pub fn token_is_live(&self, token: &str) -> bool {
        self.lock().oauth.access.contains_key(token)
    }
    /// Adds a label to a repository and returns its id.
    pub fn add_label(&self, repo: &str, name: &str, color: &str) -> String {
        let mut s = self.lock();
        let id = s.next_id("LA");
        let label = json!({"id": id, "name": name, "color": color, "description": null});
        s.repos
            .get_mut(repo)
            .expect("repo")
            .labels
            .insert(id.clone(), label);
        id
    }

    /// Edits a label's name, as `label.edited` reports.
    pub fn rename_label(&self, label: &str, name: &str) {
        let mut s = self.lock();
        for r in s.repos.values_mut() {
            if let Some(l) = r.labels.get_mut(label) {
                l["name"] = json!(name);
            }
        }
    }

    /// Adds a milestone to a repository and returns its id.
    pub fn add_milestone(&self, repo: &str, number: u64, title: &str) -> String {
        let mut s = self.lock();
        let id = s.next_id("MI");
        let m = json!({"id": id, "number": number, "title": title, "dueOn": null, "state": "OPEN"});
        s.repos
            .get_mut(repo)
            .expect("repo")
            .milestones
            .insert(id.clone(), m);
        id
    }

    // --- Issues ------------------------------------------------------------------------------

    /// Opens an issue and returns its id.
    pub fn add_issue(&self, repo: &str, number: u64, title: &str, body: &str) -> String {
        let mut s = self.lock();
        let id = s.next_id("I");
        let now = s.tick();
        s.issues.insert(
            id.clone(),
            Issue {
                repo: repo.into(),
                number,
                title: title.into(),
                body: body.into(),
                closed: None,
                author: None,
                assignees: Vec::new(),
                labels: Vec::new(),
                milestone: None,
                parent: None,
                sub_issues: Vec::new(),
                blocked_by: Vec::new(),
                created_at: now,
                updated_at: now,
                closed_at: None,
            },
        );
        id
    }

    /// Changes an issue's title and body.
    pub fn edit_issue(&self, issue: &str, title: &str, body: &str) {
        self.with_issue(issue, |i| {
            i.title = title.into();
            i.body = body.into();
        });
    }

    /// Closes an issue with a reason (`COMPLETED`, `NOT_PLANNED`, `DUPLICATE`), or none.
    pub fn close_issue(&self, issue: &str, reason: Option<&str>) {
        let mut s = self.lock();
        let now = s.tick();
        let i = s.issues.get_mut(issue).expect("issue");
        i.closed = Some(reason.unwrap_or_default().into());
        i.closed_at = Some(now);
        i.updated_at = now;
    }

    /// Sets an issue's author, assignees, labels and milestone.
    pub fn set_people_and_labels(
        &self,
        issue: &str,
        author: Option<&str>,
        assignees: &[&str],
        labels: &[&str],
        milestone: Option<&str>,
    ) {
        self.with_issue(issue, |i| {
            i.author = author.map(str::to_owned);
            i.assignees = assignees.iter().map(|s| (*s).to_owned()).collect();
            i.labels = labels.iter().map(|s| (*s).to_owned()).collect();
            i.milestone = milestone.map(str::to_owned);
        });
    }

    /// Makes `child` a sub-issue of `parent`.
    pub fn add_sub_issue(&self, parent: &str, child: &str) {
        self.with_issue(parent, |i| i.sub_issues.push(child.into()));
        self.with_issue(child, |i| i.parent = Some(parent.into()));
    }

    /// Records that `issue` is blocked by `by`.
    pub fn add_blocked_by(&self, issue: &str, by: &str) {
        self.with_issue(issue, |i| i.blocked_by.push(by.into()));
    }

    /// Deletes an issue, its comments and its items.
    pub fn delete_issue(&self, issue: &str) {
        let mut s = self.lock();
        s.issues.remove(issue);
        s.comments.retain(|_, c| c.issue != issue);
        let items: Vec<String> = s
            .items
            .iter()
            .filter(|(_, i)| i.content == Content::Issue(issue.into()))
            .map(|(id, _)| id.clone())
            .collect();
        for id in items {
            s.remove_item(&id);
        }
    }

    /// Moves an issue to another repository. GitHub gives it a new node and number; items
    /// follow it and comments get new ids. Returns the new issue's id.
    pub fn transfer_issue(&self, issue: &str, repo: &str, number: u64) -> String {
        let mut s = self.lock();
        let new = s.next_id("I");
        let now = s.tick();
        let mut i = s.issues.remove(issue).expect("issue");
        i.repo = repo.into();
        i.number = number;
        i.updated_at = now;
        s.issues.insert(new.clone(), i);
        for item in s.items.values_mut() {
            if item.content == Content::Issue(issue.into()) {
                item.content = Content::Issue(new.clone());
            }
        }
        let comments: Vec<String> = s
            .comments
            .iter()
            .filter(|(_, c)| c.issue == issue)
            .map(|(id, _)| id.clone())
            .collect();
        for id in comments {
            let mut c = s.comments.remove(&id).expect("comment");
            c.issue = new.clone();
            let cid = s.next_id("IC");
            s.comments.insert(cid, c);
        }
        new
    }

    fn with_issue(&self, issue: &str, f: impl FnOnce(&mut Issue)) {
        let mut s = self.lock();
        let now = s.tick();
        let i = s.issues.get_mut(issue).expect("issue");
        f(i);
        i.updated_at = now;
    }

    // --- Comments ----------------------------------------------------------------------------

    /// Comments on an issue and returns the comment's id.
    pub fn add_comment(&self, issue: &str, author: Option<&str>, body: &str) -> String {
        let mut s = self.lock();
        let id = s.next_id("IC");
        let now = s.tick();
        s.comments.insert(
            id.clone(),
            Comment {
                issue: issue.into(),
                body: body.into(),
                author: author.map(str::to_owned),
                created_at: now,
                updated_at: now,
            },
        );
        id
    }

    /// Deletes a comment.
    pub fn delete_comment(&self, comment: &str) {
        self.lock().comments.remove(comment);
    }

    // --- Projects ----------------------------------------------------------------------------

    /// Adds an org Project with a Status field holding `statuses`, and returns its id.
    pub fn add_project(&self, owner: &str, number: u64, title: &str, statuses: &[&str]) -> String {
        let mut s = self.lock();
        let id = s.next_id("PVT");
        let status_field = s.next_id("PVTSSF");
        let options: Vec<Value> = statuses
            .iter()
            .map(|n| {
                let oid = s.next_hex();
                json!({"id": oid, "name": n, "color": "GRAY"})
            })
            .collect();
        let fields = vec![
            json!({"__typename": "ProjectV2Field", "id": s.next_id("PVTF"), "name": "Title", "dataType": "TITLE"}),
            json!({"__typename": "ProjectV2SingleSelectField", "id": status_field, "name": "Status", "options": options}),
        ];
        s.projects.insert(
            id.clone(),
            Project {
                owner: owner.into(),
                number,
                title: title.into(),
                fields,
                order: Vec::new(),
            },
        );
        id
    }

    /// The ids of a Project's fields, by name.
    pub fn field(&self, project: &str, name: &str) -> String {
        let s = self.lock();
        let p = s.projects.get(project).expect("project");
        p.fields
            .iter()
            .find(|f| f["name"] == name)
            .and_then(|f| f["id"].as_str())
            .expect("field")
            .to_owned()
    }

    /// The id of a single-select option, by field and option name.
    pub fn option(&self, project: &str, field: &str, name: &str) -> String {
        let s = self.lock();
        let p = s.projects.get(project).expect("project");
        let f = p.fields.iter().find(|f| f["name"] == field).expect("field");
        f["options"]
            .as_array()
            .expect("single select")
            .iter()
            .find(|o| o["name"] == name)
            .and_then(|o| o["id"].as_str())
            .expect("option")
            .to_owned()
    }

    /// Adds a field of `data_type` (`NUMBER`, `DATE`, `TEXT`) and returns its id.
    pub fn add_field(&self, project: &str, name: &str, data_type: &str) -> String {
        let mut s = self.lock();
        let id = s.next_id("PVTF");
        let f =
            json!({"__typename": "ProjectV2Field", "id": id, "name": name, "dataType": data_type});
        s.projects.get_mut(project).expect("project").fields.push(f);
        id
    }

    /// Adds a single-select field and returns its id.
    pub fn add_select_field(&self, project: &str, name: &str, options: &[&str]) -> String {
        let mut s = self.lock();
        let id = s.next_id("PVTSSF");
        let options: Vec<Value> = options
            .iter()
            .map(|n| json!({"id": s.next_hex(), "name": n, "color": "GRAY"}))
            .collect();
        let f = json!({"__typename": "ProjectV2SingleSelectField", "id": id, "name": name, "options": options});
        s.projects.get_mut(project).expect("project").fields.push(f);
        id
    }

    /// Adds an option to a single-select field and returns its id.
    pub fn add_option(&self, project: &str, field: &str, name: &str) -> String {
        let mut s = self.lock();
        let oid = s.next_hex();
        let p = s.projects.get_mut(project).expect("project");
        let f = p
            .fields
            .iter_mut()
            .find(|f| f["name"] == field)
            .expect("field");
        f["options"]
            .as_array_mut()
            .expect("single select")
            .push(json!({"id": oid, "name": name, "color": "GRAY"}));
        oid
    }

    /// Removes an option from a single-select field.
    pub fn remove_option(&self, project: &str, field: &str, option: &str) {
        let mut s = self.lock();
        let p = s.projects.get_mut(project).expect("project");
        let f = p
            .fields
            .iter_mut()
            .find(|f| f["name"] == field)
            .expect("field");
        f["options"]
            .as_array_mut()
            .expect("single select")
            .retain(|o| o["id"] != option);
    }

    /// Adds an item at the bottom of the board and returns its id.
    pub fn add_item(&self, project: &str, content: Content) -> String {
        let mut s = self.lock();
        let id = s.next_id("PVTI");
        let now = s.tick();
        s.items.insert(
            id.clone(),
            Item {
                project: project.into(),
                content,
                archived: false,
                updated_at: now,
                values: BTreeMap::new(),
            },
        );
        s.projects
            .get_mut(project)
            .expect("project")
            .order
            .push(id.clone());
        id
    }

    /// Sets a single-select value.
    pub fn set_select(&self, item: &str, field: &str, option: &str) {
        self.set_value(
            item,
            field,
            json!({"__typename": "ProjectV2ItemFieldSingleSelectValue", "optionId": option, "field": {"id": field}}),
        );
    }

    /// Sets a number value.
    pub fn set_number(&self, item: &str, field: &str, number: f64) {
        self.set_value(
            item,
            field,
            json!({"__typename": "ProjectV2ItemFieldNumberValue", "number": number, "field": {"id": field}}),
        );
    }

    /// Sets a date value.
    pub fn set_date(&self, item: &str, field: &str, date: NaiveDate) {
        self.set_value(
            item,
            field,
            json!({"__typename": "ProjectV2ItemFieldDateValue", "date": date, "field": {"id": field}}),
        );
    }

    /// Clears a value.
    pub fn clear_value(&self, item: &str, field: &str) {
        self.with_item(item, |i| {
            i.values.remove(field);
        });
    }

    fn set_value(&self, item: &str, field: &str, value: Value) {
        self.with_item(item, |i| {
            i.values.insert(field.into(), value);
        });
    }

    /// Archives or restores an item.
    pub fn set_archived(&self, item: &str, archived: bool) {
        self.with_item(item, |i| i.archived = archived);
    }

    /// Deletes an item.
    pub fn delete_item(&self, item: &str) {
        self.lock().remove_item(item);
    }

    /// Moves an item after `after` on the board, or to the top.
    pub fn move_item(&self, item: &str, after: Option<&str>) {
        let mut s = self.lock();
        let now = s.tick();
        let project = s.items.get(item).expect("item").project.clone();
        let order = &mut s.projects.get_mut(&project).expect("project").order;
        order.retain(|i| i != item);
        let at = after.map_or(0, |a| order.iter().position(|i| i == a).expect("after") + 1);
        order.insert(at, item.into());
        s.items.get_mut(item).expect("item").updated_at = now;
    }

    fn with_item(&self, item: &str, f: impl FnOnce(&mut Item)) {
        let mut s = self.lock();
        let now = s.tick();
        let i = s.items.get_mut(item).expect("item");
        f(i);
        i.updated_at = now;
    }
}

impl State {
    fn next_id(&mut self, prefix: &str) -> String {
        self.seq += 1;
        format!("{prefix}_fake{}", self.seq)
    }

    fn next_hex(&mut self) -> String {
        self.seq += 1;
        format!("{:08x}", self.seq)
    }

    /// A strictly increasing clock, so every change has its own `updatedAt`.
    fn tick(&mut self) -> DateTime<Utc> {
        let next = match self.clock {
            Some(c) => (c + Duration::seconds(1)).max(Utc::now()),
            None => Utc::now(),
        };
        self.clock = Some(next);
        next
    }

    fn remove_item(&mut self, item: &str) {
        if let Some(i) = self.items.remove(item)
            && let Some(p) = self.projects.get_mut(&i.project)
        {
            p.order.retain(|x| x != item);
        }
    }

    fn repo_json(&self, id: &str) -> Value {
        let r = &self.repos[id];
        json!({"id": id, "name": r.name, "owner": {"login": r.owner},
            "isPrivate": r.private, "isArchived": r.archived})
    }

    fn actor(&self, user: Option<&String>) -> Value {
        let Some(u) = user.and_then(|u| self.users.get(u)) else {
            return Value::Null;
        };
        json!({"__typename": "User", "login": u["login"], "avatarUrl": u["avatarUrl"], "id": u["id"]})
    }

    fn issue_json(&self, id: &str) -> Value {
        let i = &self.issues[id];
        let repo = &self.repos[&i.repo];
        let page = |ids: Vec<Value>| json!({"totalCount": ids.len(), "nodes": ids});
        let node = |id: &String| json!({"id": id});
        let comments = self.comments.values().filter(|c| c.issue == id).count();
        let items: Vec<Value> = self
            .items
            .iter()
            .filter(|(_, it)| it.content == Content::Issue(id.into()))
            .map(|(iid, it)| json!({"id": iid, "project": {"id": it.project}}))
            .collect();
        let (state, reason) = match &i.closed {
            None => ("OPEN", Value::Null),
            Some(r) if r.is_empty() => ("CLOSED", Value::Null),
            Some(r) => ("CLOSED", json!(r)),
        };
        json!({
            "__typename": "Issue", "id": id, "number": i.number, "title": i.title, "body": i.body,
            "state": state, "stateReason": reason,
            "createdAt": i.created_at, "updatedAt": i.updated_at, "closedAt": i.closed_at,
            "repository": self.repo_json(&i.repo),
            "author": self.actor(i.author.as_ref()),
            "assignees": page(i.assignees.iter().filter_map(|u| self.users.get(u).cloned()).collect()),
            "labels": page(i.labels.iter().filter_map(|l| repo.labels.get(l).cloned()).collect()),
            "milestone": i.milestone.as_ref().and_then(|m| repo.milestones.get(m)).cloned(),
            "issueType": null,
            "parent": i.parent.as_ref().map(node),
            "subIssues": page(i.sub_issues.iter().map(node).collect()),
            "blockedBy": page(i.blocked_by.iter().map(node).collect()),
            "comments": {"totalCount": comments},
            "projectItems": {"nodes": items},
        })
    }

    fn comment_json(&self, id: &str) -> Value {
        let c = &self.comments[id];
        json!({"__typename": "IssueComment", "id": id, "body": c.body,
            "createdAt": c.created_at, "updatedAt": c.updated_at,
            "author": self.actor(c.author.as_ref()), "issue": {"id": c.issue}})
    }

    fn item_json(&self, id: &str) -> Value {
        let i = &self.items[id];
        let (kind, content) = match &i.content {
            Content::Issue(issue) if self.issues.contains_key(issue) => {
                ("ISSUE", json!({"__typename": "Issue", "id": issue}))
            }
            Content::Issue(_) => ("REDACTED", Value::Null),
            Content::PullRequest => ("PULL_REQUEST", json!({"__typename": "PullRequest"})),
            Content::Draft => ("DRAFT_ISSUE", json!({"__typename": "DraftIssue"})),
        };
        let values: Vec<&Value> = i.values.values().collect();
        json!({"__typename": "ProjectV2Item", "id": id, "type": kind, "isArchived": i.archived,
            "updatedAt": i.updated_at, "project": {"id": i.project}, "content": content,
            "fieldValues": {"totalCount": values.len(), "nodes": values}})
    }

    fn project_json(&self, id: &str) -> Value {
        let p = &self.projects[id];
        json!({"__typename": "ProjectV2", "id": id, "title": p.title, "number": p.number,
            "owner": {"login": p.owner},
            "fields": {"totalCount": p.fields.len(), "nodes": p.fields},
            "workflows": {"nodes": []}})
    }

    /// Pages `all` with an index cursor.
    fn page(&self, all: Vec<Value>, after: Option<&str>) -> Value {
        let start = after.and_then(|a| a.parse::<usize>().ok()).unwrap_or(0);
        let end = (start + self.page_size).min(all.len());
        let nodes = all.get(start..end).unwrap_or_default();
        json!({"totalCount": all.len(),
            "pageInfo": {"hasNextPage": end < all.len(), "endCursor": end.to_string()},
            "nodes": nodes})
    }

    fn answer(&mut self, op: &str, vars: &Value) -> Value {
        *self.calls.entry(op.into()).or_default() += 1;
        let id = vars["id"].as_str().unwrap_or_default();
        let after = vars["after"].as_str();
        let typed = |v: Option<Value>| json!({"node": v});
        match op {
            "Issue" => typed(self.issues.contains_key(id).then(|| self.issue_json(id))),
            "Issues" => {
                let nodes: Vec<Value> = vars["ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|i| {
                        let i = i.as_str().unwrap_or_default();
                        if self.issues.contains_key(i) {
                            self.issue_json(i)
                        } else {
                            Value::Null
                        }
                    })
                    .collect();
                json!({"nodes": nodes})
            }
            "IssueByRef" => {
                let repo = self.repos.iter().find(|(_, r)| {
                    r.owner
                        .eq_ignore_ascii_case(vars["owner"].as_str().unwrap_or_default())
                        && r.name
                            .eq_ignore_ascii_case(vars["name"].as_str().unwrap_or_default())
                });
                let Some((rid, _)) = repo else {
                    return json!({"repository": null});
                };
                let issue = self
                    .issues
                    .iter()
                    .find(|(_, i)| &i.repo == rid && json!(i.number) == vars["number"])
                    .map(|(iid, _)| self.issue_json(iid));
                json!({"repository": {"issue": issue}})
            }
            "IssueAssigneesPage" | "IssueLabelsPage" | "IssueSubIssuesPage"
            | "IssueBlockedByPage" => {
                let Some(full) = self.issues.contains_key(id).then(|| self.issue_json(id)) else {
                    return typed(None);
                };
                let field = match op {
                    "IssueAssigneesPage" => "assignees",
                    "IssueLabelsPage" => "labels",
                    "IssueSubIssuesPage" => "subIssues",
                    _ => "blockedBy",
                };
                let all = full[field]["nodes"].as_array().cloned().unwrap_or_default();
                typed(Some(
                    json!({"__typename": "Issue", field: self.page(all, after)}),
                ))
            }
            "IssueComments" => {
                if !self.issues.contains_key(id) {
                    return typed(None);
                }
                let all: Vec<Value> = self
                    .comments
                    .iter()
                    .filter(|(_, c)| c.issue == id)
                    .map(|(cid, _)| self.comment_json(cid))
                    .collect();
                typed(Some(
                    json!({"__typename": "Issue", "comments": self.page(all, after)}),
                ))
            }
            "Comment" => typed(
                self.comments
                    .contains_key(id)
                    .then(|| self.comment_json(id)),
            ),
            "ProjectItems" | "ProjectItemIds" => {
                let Some(p) = self.projects.get(id) else {
                    return typed(None);
                };
                let all: Vec<Value> = p
                    .order
                    .iter()
                    .filter(|i| !self.items[*i].archived)
                    .map(|i| self.item_json(i))
                    .collect();
                typed(Some(
                    json!({"__typename": "ProjectV2", "items": self.page(all, after)}),
                ))
            }
            "ProjectItem" => typed(self.items.contains_key(id).then(|| self.item_json(id))),
            "ProjectDefinition" => typed(
                self.projects
                    .contains_key(id)
                    .then(|| self.project_json(id)),
            ),
            "Repo" => typed(self.repos.contains_key(id).then(|| {
                let mut r = self.repo_json(id);
                r["__typename"] = json!("Repository");
                r
            })),
            "RepoIssuesSince" => {
                if !self.repos.contains_key(id) {
                    return typed(None);
                }
                let since: DateTime<Utc> = vars["since"]
                    .as_str()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_default();
                let mut hits: Vec<(&String, &Issue)> = self
                    .issues
                    .iter()
                    .filter(|(_, i)| i.repo == id && i.updated_at >= since)
                    .collect();
                hits.sort_by_key(|(_, i)| i.updated_at);
                let all = hits
                    .into_iter()
                    .map(|(iid, i)| json!({"id": iid, "updatedAt": i.updated_at}))
                    .collect();
                typed(Some(
                    json!({"__typename": "Repository", "issues": self.page(all, after)}),
                ))
            }
            "Team" => {
                let Some(t) = self.teams.get(id) else {
                    return typed(None);
                };
                let all = t
                    .members
                    .iter()
                    .filter_map(|u| self.users.get(u).cloned())
                    .collect();
                typed(Some(json!({"__typename": "Team", "id": id, "slug": t.slug,
                    "organization": {"login": t.org}, "members": self.page(all, after)})))
            }
            "ProjectByNumber" => {
                let (org, number) = (vars["org"].as_str(), vars["number"].as_u64());
                let project = self
                    .projects
                    .iter()
                    .find(|(_, p)| Some(p.owner.as_str()) == org && Some(p.number) == number)
                    .map(|(id, _)| json!({"id": id}));
                json!({"organization": {"projectV2": project}})
            }
            "TeamBySlug" => {
                let (org, slug) = (vars["org"].as_str(), vars["slug"].as_str());
                let team = self
                    .teams
                    .iter()
                    .find(|(_, t)| Some(t.org.as_str()) == org && Some(t.slug.as_str()) == slug)
                    .map(|(id, t)| json!({"id": id, "slug": t.slug}));
                json!({"organization": {"team": team}})
            }
            _ => json!({"__unknown": op}),
        }
    }
}

struct Tokens;

impl Respond for Tokens {
    fn respond(&self, _: &Request) -> ResponseTemplate {
        ResponseTemplate::new(201).set_body_json(json!({
            "token": "ghs_fake", "expires_at": Utc::now() + Duration::hours(1)
        }))
    }
}

struct GraphQl(Arc<Mutex<State>>);

impl Respond for GraphQl {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let Ok(body) = serde_json::from_slice::<Value>(&req.body) else {
            return ResponseTemplate::new(400);
        };
        let op = body["operationName"].as_str().unwrap_or_default();
        let data = self
            .0
            .lock()
            .expect("fake lock")
            .answer(op, &body["variables"]);
        if data.get("__unknown").is_some() {
            return ResponseTemplate::new(200).set_body_json(json!({
                "data": null, "errors": [{"message": format!("fake GitHub has no {op}")}]
            }));
        }
        ResponseTemplate::new(200).set_body_json(json!({ "data": data }))
    }
}

impl State {
    fn user_by_login(&self, login: &str) -> Option<&Value> {
        self.users.values().find(|u| {
            u["login"]
                .as_str()
                .is_some_and(|l| l.eq_ignore_ascii_case(login))
        })
    }

    /// A REST user, as `GET /user` returns it.
    fn rest_user(u: &Value) -> Value {
        json!({"node_id": u["id"], "login": u["login"], "name": u["name"],
            "avatar_url": u["avatarUrl"]})
    }

    fn issue_tokens(&mut self, user: String) -> Value {
        let access = format!("ghu_{}", self.next_hex());
        let refresh = format!("ghr_{}", self.next_hex());
        self.oauth.access.insert(access.clone(), user.clone());
        let mut body = json!({"access_token": access, "token_type": "bearer", "scope": ""});
        if let Some(life) = self.oauth.lifetime {
            self.oauth.refresh.insert(refresh.clone(), user);
            body["expires_in"] = json!(life);
            body["refresh_token"] = json!(refresh);
            body["refresh_token_expires_in"] = json!(15_811_200);
        }
        body
    }
}

/// `POST /login/oauth/access_token`: the code grant with a PKCE check, and the refresh grant,
/// which retires the old refresh token as GitHub does.
struct OAuthToken(Arc<Mutex<State>>);

impl Respond for OAuthToken {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let form: HashMap<String, String> = url::form_urlencoded::parse(&req.body)
            .into_owned()
            .collect();
        let mut s = self.0.lock().expect("fake lock");
        let error = |e: &str| {
            ResponseTemplate::new(200).set_body_json(json!({"error": e,
            "error_description": format!("fake: {e}")}))
        };
        if form.get("client_secret").is_none_or(String::is_empty) {
            return error("incorrect_client_credentials");
        }
        let body = if form.get("grant_type").map(String::as_str) == Some("refresh_token") {
            *s.calls.entry("oauth:refresh".into()).or_default() += 1;
            let token = form.get("refresh_token").cloned().unwrap_or_default();
            let Some(user) = s.oauth.refresh.remove(&token) else {
                return error("bad_refresh_token");
            };
            s.issue_tokens(user)
        } else {
            *s.calls.entry("oauth:code".into()).or_default() += 1;
            let code = form.get("code").cloned().unwrap_or_default();
            let Some((user, challenge)) = s.oauth.codes.remove(&code) else {
                return error("bad_verification_code");
            };
            let verifier = form.get("code_verifier").cloned().unwrap_or_default();
            if s256(&verifier) != challenge {
                return error("invalid_grant");
            }
            s.issue_tokens(user)
        };
        ResponseTemplate::new(200).set_body_json(body)
    }
}

/// The REST endpoints sign-in uses: `/user`, `/users/{login}` and team memberships.
struct Rest(Arc<Mutex<State>>);

impl Respond for Rest {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let s = self.0.lock().expect("fake lock");
        let not_found =
            || ResponseTemplate::new(404).set_body_json(json!({"message": "Not Found"}));
        let parts: Vec<&str> = req.url.path().trim_start_matches('/').split('/').collect();
        match parts.as_slice() {
            ["user"] => {
                let token = req
                    .headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.strip_prefix("Bearer "))
                    .unwrap_or_default();
                match s.oauth.access.get(token).and_then(|u| s.users.get(u)) {
                    Some(u) => ResponseTemplate::new(200).set_body_json(State::rest_user(u)),
                    None => ResponseTemplate::new(401)
                        .set_body_json(json!({"message": "Bad credentials"})),
                }
            }
            ["users", login] => match s.user_by_login(login) {
                Some(u) => ResponseTemplate::new(200).set_body_json(State::rest_user(u)),
                None => not_found(),
            },
            ["orgs", org, "installation"] => {
                let known = s.repos.values().any(|r| r.owner.eq_ignore_ascii_case(org))
                    || s.projects.values().any(|p| p.owner.eq_ignore_ascii_case(org))
                    || s.teams.values().any(|t| t.org.eq_ignore_ascii_case(org));
                if known {
                    ResponseTemplate::new(200).set_body_json(json!({"id": INSTALLATION}))
                } else {
                    not_found()
                }
            }
            ["orgs", org, "teams", slug, "memberships", login] => {
                let Some(user) = s.user_by_login(login).and_then(|u| u["id"].as_str()) else {
                    return not_found();
                };
                let member = s.teams.values().any(|t| {
                    t.org.eq_ignore_ascii_case(org)
                        && t.slug == *slug
                        && t.members.iter().any(|m| m == user)
                });
                if member {
                    ResponseTemplate::new(200)
                        .set_body_json(json!({"state": "active", "role": "member"}))
                } else {
                    not_found()
                }
            }
            _ => not_found(),
        }
    }
}

/// PKCE's S256 transform.
fn s256(verifier: &str) -> String {
    use base64::Engine;
    use sha2::Digest;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier))
}
