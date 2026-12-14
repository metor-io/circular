//! The fake's repository contents (plan 14): branches, commits, blobs and pull requests, the
//! REST reads documents use, and the mutations that commit, branch and open pull requests.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use base64::Engine;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wiremock::{Request, Respond, ResponseTemplate};

use super::{FakeGitHub, Refusal, State, bad_credentials, bearer};

mod revisions;

/// Every repo's contents.
#[derive(Default)]
pub(super) struct Git {
    defaults: HashMap<String, String>,
    /// (repo, branch) to commit.
    branches: BTreeMap<(String, String), String>,
    commits: HashMap<String, Commit>,
    blobs: HashMap<String, Vec<u8>>,
    pulls: BTreeMap<String, Pull>,
    next: u64,
    /// Repos the App may not read or write the contents of.
    pub(super) denied: HashSet<String>,
    /// Commits GitHub no longer serves, as after garbage collection of a force push.
    gone: HashSet<String>,
    /// The most files a compare lists; GitHub's 300 unless a test lowers it.
    compare_limit: Option<usize>,
    /// The longest blob text GraphQL returns before `isTruncated`.
    text_limit: Option<usize>,
}

struct Commit {
    /// Path to blob.
    tree: BTreeMap<String, String>,
    message: String,
    author: String,
    parents: Vec<String>,
    date: DateTime<Utc>,
}

/// GraphQL's blob text limit in the fake, low enough for a test to pass it.
const TEXT_LIMIT: usize = 100_000;

/// A pull request, as a test sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakePull {
    pub id: String,
    pub repo: String,
    pub number: u64,
    pub head: String,
    pub base: String,
    pub title: String,
    pub body: String,
    pub draft: bool,
    /// `OPEN`, `CLOSED` or `MERGED`.
    pub state: String,
    pub author: String,
}

struct Pull {
    view: FakePull,
    /// The base commit the head branched from, so a merge applies only the head's changes.
    fork: String,
    approved: bool,
    checks: Option<String>,
}

fn oid(seed: &[u8]) -> String {
    let hex = format!("{:x}", Sha256::digest(seed));
    hex[..40].to_owned()
}

impl Git {
    fn ensure(&mut self, repo: &str) {
        if self.defaults.contains_key(repo) {
            return;
        }
        self.defaults.insert(repo.to_owned(), "main".to_owned());
        let root = self.new_commit(BTreeMap::new(), "Initial commit", "installation", Vec::new());
        self.branches.insert((repo.to_owned(), "main".to_owned()), root);
    }

    fn new_commit(
        &mut self,
        tree: BTreeMap<String, String>,
        message: &str,
        author: &str,
        parents: Vec<String>,
    ) -> String {
        self.next += 1;
        let id = oid(format!("commit {} {message}", self.next).as_bytes());
        // Commits are a minute apart, from a fixed start, so their order is their dates'.
        let date = DateTime::from_timestamp(1_780_000_000 + 60 * i64::try_from(self.next).unwrap_or(0), 0)
            .unwrap_or_default();
        self.commits.insert(
            id.clone(),
            Commit {
                tree,
                message: message.to_owned(),
                author: author.to_owned(),
                parents,
                date,
            },
        );
        id
    }

    fn blob(&mut self, bytes: &[u8]) -> String {
        let id = oid(&[b"blob ".as_slice(), bytes].concat());
        self.blobs.insert(id.clone(), bytes.to_vec());
        id
    }

    fn default_branch(&mut self, repo: &str) -> String {
        self.ensure(repo);
        self.defaults[repo].clone()
    }

    fn head(&mut self, repo: &str, branch: &str) -> Option<String> {
        self.ensure(repo);
        self.branches.get(&(repo.to_owned(), branch.to_owned())).cloned()
    }

    /// The commit a branch name or commit id names.
    fn resolve(&mut self, repo: &str, reference: &str) -> Option<String> {
        if self.commits.contains_key(reference) {
            return Some(reference.to_owned());
        }
        self.head(repo, reference)
    }

    /// Commits `additions` and `deletions` on `branch`, refusing if it moved from `expected`.
    #[allow(clippy::too_many_arguments)]
    fn commit(
        &mut self,
        repo: &str,
        branch: &str,
        expected: Option<&str>,
        additions: &[(String, Vec<u8>)],
        deletions: &[String],
        message: &str,
        author: &str,
    ) -> Result<String, Refusal> {
        let Some(head) = self.head(repo, branch) else {
            return Err(("NOT_FOUND", format!("no branch {branch}")));
        };
        if expected.is_some_and(|e| e != head) {
            return Err((
                "STALE_DATA",
                format!("Expected branch to point to \"{}\" but it did not. Pull and try again.", expected.unwrap_or_default()),
            ));
        }
        let mut tree = self.commits[&head].tree.clone();
        for path in deletions {
            if tree.remove(path).is_none() {
                return Err(("UNPROCESSABLE", format!("no file {path} to delete")));
            }
        }
        for (path, bytes) in additions {
            let blob = self.blob(bytes);
            tree.insert(path.clone(), blob);
        }
        let commit = self.new_commit(tree, message, author, vec![head]);
        self.branches
            .insert((repo.to_owned(), branch.to_owned()), commit.clone());
        Ok(commit)
    }

    fn file(&mut self, repo: &str, reference: &str, path: &str) -> Option<(String, Vec<u8>)> {
        let commit = self.resolve(repo, reference)?;
        let blob = self.commits[&commit].tree.get(path)?.clone();
        let bytes = self.blobs[&blob].clone();
        Some((blob, bytes))
    }
}

impl FakeGitHub {
    /// Pushes a file to `branch` of `repo` as `author` (a login or `someone`), creating the
    /// branch from the default branch if it doesn't exist. Returns the new commit.
    pub fn push_file(&self, repo: &str, branch: &str, path: &str, contents: &str) -> String {
        let mut s = self.lock();
        let git = &mut s.git;
        let default = git.default_branch(repo);
        if git.head(repo, branch).is_none() {
            let base = git.head(repo, &default).expect("default branch");
            git.branches
                .insert((repo.to_owned(), branch.to_owned()), base);
        }
        git.commit(
            repo,
            branch,
            None,
            &[(path.to_owned(), contents.as_bytes().to_vec())],
            &[],
            &format!("Update {path}"),
            "someone",
        )
        .expect("push")
    }

    /// Deletes a file on `branch` of `repo`.
    pub fn remove_file(&self, repo: &str, branch: &str, path: &str) -> String {
        let mut s = self.lock();
        s.git
            .commit(repo, branch, None, &[], &[path.to_owned()], &format!("Delete {path}"), "someone")
            .expect("delete")
    }

    /// The text of a file on a branch, if it has one.
    pub fn file(&self, repo: &str, branch: &str, path: &str) -> Option<String> {
        let mut s = self.lock();
        let (_, bytes) = s.git.file(repo, branch, path)?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Where a branch points, if it exists.
    pub fn head(&self, repo: &str, branch: &str) -> Option<String> {
        self.lock().git.head(repo, branch)
    }

    /// A commit's message and author.
    pub fn commit_message(&self, commit: &str) -> (String, String) {
        let s = self.lock();
        let c = &s.git.commits[commit];
        (c.message.clone(), c.author.clone())
    }

    /// The pull requests of `repo`, oldest first.
    pub fn pulls(&self, repo: &str) -> Vec<FakePull> {
        let s = self.lock();
        s.git
            .pulls
            .values()
            .filter(|p| p.view.repo == repo)
            .map(|p| p.view.clone())
            .collect()
    }

    /// Merges a pull request, as someone does on github.com: the head's changes since it
    /// branched land on the base.
    pub fn merge_pull(&self, id: &str) {
        let mut s = self.lock();
        let git = &mut s.git;
        let (repo, head, base, fork) = {
            let p = &git.pulls[id];
            (p.view.repo.clone(), p.view.head.clone(), p.view.base.clone(), p.fork.clone())
        };
        let head_commit = git.head(&repo, &head).expect("head");
        let head_tree = git.commits[&head_commit].tree.clone();
        let fork_tree = git.commits[&fork].tree.clone();
        let base_head = git.head(&repo, &base).expect("base");
        let mut tree = git.commits[&base_head].tree.clone();
        for (path, blob) in &head_tree {
            if fork_tree.get(path) != Some(blob) {
                tree.insert(path.clone(), blob.clone());
            }
        }
        for path in fork_tree.keys() {
            if !head_tree.contains_key(path) {
                tree.remove(path);
            }
        }
        let title = git.pulls[id].view.title.clone();
        let commit = git.new_commit(tree, &title, "someone", vec![base_head]);
        git.branches.insert((repo, base), commit);
        git.pulls.get_mut(id).expect("pull").view.state = "MERGED".into();
    }

    /// Closes a pull request unmerged.
    pub fn close_pull(&self, id: &str) {
        self.lock().git.pulls.get_mut(id).expect("pull").view.state = "CLOSED".into();
    }

    /// Approves a pull request and sets its checks.
    pub fn review_pull(&self, id: &str, approved: bool, checks: Option<&str>) {
        let mut s = self.lock();
        let p = s.git.pulls.get_mut(id).expect("pull");
        p.approved = approved;
        p.checks = checks.map(str::to_owned);
    }

    /// Makes GitHub refuse the App's reads and writes of `repo`'s contents.
    pub fn deny_contents(&self, repo: &str) {
        self.lock().git.denied.insert(repo.to_owned());
    }

    /// A `push` delivery's payload for `branch` of `repo`.
    pub fn push_payload(&self, repo: &str, branch: &str) -> Value {
        let mut s = self.lock();
        let default = s.git.default_branch(repo);
        let r = &s.repos[repo];
        json!({"ref": format!("refs/heads/{branch}"),
            "repository": {"node_id": repo, "name": r.name, "owner": {"login": r.owner},
                "default_branch": default},
            "installation": {"id": super::INSTALLATION}})
    }

    /// A `pull_request` delivery's payload for pull request `id`.
    pub fn pull_payload(&self, id: &str, action: &str) -> Value {
        let s = self.lock();
        let p = &s.git.pulls[id].view;
        json!({"action": action, "pull_request": {"node_id": p.id, "number": p.number,
                "head": {"ref": p.head}, "base": {"ref": p.base}},
            "repository": {"node_id": p.repo},
            "installation": {"id": super::INSTALLATION}})
    }
}

impl State {
    /// `owner/name` to repo id.
    fn repo_named(&self, full: &str) -> Option<String> {
        let (owner, name) = full.split_once('/')?;
        self.repos
            .iter()
            .find(|(_, r)| r.owner.eq_ignore_ascii_case(owner) && r.name.eq_ignore_ascii_case(name))
            .map(|(id, _)| id.clone())
    }

    /// The document GraphQL the fake answers, if `op` is one.
    pub(super) fn answer_git(&mut self, op: &str, vars: &Value) -> Option<Value> {
        let id = vars["id"].as_str().unwrap_or_default();
        let node = match op {
            "RepoDefault" => self.repos.contains_key(id).then(|| {
                let default = self.git.default_branch(id);
                let head = self.git.head(id, &default).expect("default head");
                let r = &self.repos[id];
                json!({"__typename": "Repository", "nameWithOwner": format!("{}/{}", r.owner, r.name),
                    "defaultBranchRef": {"name": default, "target": {"oid": head}}})
            }),
            "PullRequest" => self.git.pulls.get(id).map(|p| {
                let v = &p.view;
                let rollup = p.checks.as_ref().map(|c| json!({"state": c}));
                json!({"__typename": "PullRequest", "id": v.id, "number": v.number,
                    "url": format!("https://github.example/pull/{}", v.number),
                    "state": if v.state == "OPEN" { "OPEN" } else { v.state.as_str() },
                    "isDraft": v.draft, "mergeable": "MERGEABLE",
                    "reviewDecision": if p.approved { Some("APPROVED") } else { None },
                    "headRefName": v.head,
                    "commits": {"nodes": [{"commit": {"statusCheckRollup": rollup}}]}})
            }),
            _ => return None,
        };
        *self.calls.entry(op.into()).or_default() += 1;
        Some(json!({"node": node}))
    }

    /// The document mutations, if `field` is one.
    pub(super) fn mutate_git(
        &mut self,
        field: &str,
        input: &Value,
        actor: &str,
    ) -> Option<Result<Value, Refusal>> {
        let s = |k: &str| input[k].as_str().unwrap_or_default().to_owned();
        Some(match field {
            "createRef" => (|| {
                let repo = s("repositoryId");
                if self.git.denied.contains(&repo) {
                    return Err(("FORBIDDEN", "Resource not accessible by integration".into()));
                }
                let name = s("name");
                let branch = name.strip_prefix("refs/heads/").unwrap_or(&name).to_owned();
                if self.git.head(&repo, &branch).is_some() {
                    return Err(("UNPROCESSABLE", format!("A ref named {name} already exists")));
                }
                self.git.branches.insert((repo, branch.clone()), s("oid"));
                Ok(json!({"ref": {"id": format!("REF_{branch}")}}))
            })(),
            "createCommitOnBranch" => (|| {
                let full = input["branch"]["repositoryNameWithOwner"].as_str().unwrap_or_default();
                let branch = input["branch"]["branchName"].as_str().unwrap_or_default();
                let Some(repo) = self.repo_named(full) else {
                    return Err(("NOT_FOUND", format!("no repo {full}")));
                };
                if self.git.denied.contains(&repo) {
                    return Err(("FORBIDDEN", "Resource not accessible by integration".into()));
                }
                let b64 = base64::engine::general_purpose::STANDARD;
                let changes = &input["fileChanges"];
                let additions: Vec<(String, Vec<u8>)> = changes["additions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|a| {
                        let path = a["path"].as_str().unwrap_or_default().to_owned();
                        let bytes = b64.decode(a["contents"].as_str().unwrap_or_default()).unwrap_or_default();
                        (path, bytes)
                    })
                    .collect();
                let deletions: Vec<String> = changes["deletions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|d| d["path"].as_str().map(str::to_owned))
                    .collect();
                let headline = input["message"]["headline"].as_str().unwrap_or_default();
                let body = input["message"]["body"].as_str().unwrap_or_default();
                let message = match body.is_empty() {
                    true => headline.to_owned(),
                    false => format!("{headline}\n\n{body}"),
                };
                let expected = input["expectedHeadOid"].as_str();
                let commit = self.git.commit(
                    &repo, branch, expected, &additions, &deletions, &message, actor,
                )?;
                self.branch_moved(&repo, branch, &commit);
                Ok(json!({"commit": {"oid": commit}}))
            })(),
            "createPullRequest" => (|| {
                let repo = s("repositoryId");
                let (head, base) = (s("headRefName"), s("baseRefName"));
                let Some(fork) = self.git.head(&repo, &base) else {
                    return Err(("NOT_FOUND", format!("no branch {base}")));
                };
                if self.git.head(&repo, &head).is_none() {
                    return Err(("NOT_FOUND", format!("no branch {head}")));
                }
                let number = 1000 + self.git.pulls.len() as u64 + 1;
                let id = format!("PR_fake{number}");
                self.git.pulls.insert(
                    id.clone(),
                    Pull {
                        view: FakePull {
                            id: id.clone(),
                            repo,
                            number,
                            head,
                            base,
                            title: s("title"),
                            body: s("body"),
                            draft: input["draft"].as_bool().unwrap_or(false),
                            state: "OPEN".into(),
                            author: actor.to_owned(),
                        },
                        fork,
                        approved: false,
                        checks: None,
                    },
                );
                Ok(json!({"pullRequest": {"id": id}}))
            })(),
            _ => return None,
        })
    }
}

/// The REST reads documents make: branch refs, trees and contents.
pub(super) struct GitRest(pub(super) Arc<Mutex<State>>);

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Respond for GitRest {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let mut s = self.0.lock().expect("fake lock");
        let not_found = || ResponseTemplate::new(404).set_body_json(json!({"message": "Not Found"}));
        if s.rejects(bearer(req)) {
            return bad_credentials();
        }
        let path = req.url.path().trim_start_matches('/');
        let query: HashMap<String, String> = req.url.query_pairs().into_owned().collect();
        let mut parts = path.splitn(4, '/');
        let (Some("repos"), Some(owner), Some(name), Some(rest)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return not_found();
        };
        let Some(repo) = s.repo_named(&format!("{owner}/{name}")) else {
            return not_found();
        };
        if s.git.denied.contains(&repo) {
            return ResponseTemplate::new(403)
                .set_body_json(json!({"message": "Resource not accessible by integration"}));
        }
        let call = match rest.split('/').next() {
            Some(first @ ("compare" | "pulls")) => first.to_owned(),
            _ => rest.split('/').take(2).collect::<Vec<_>>().join("/"),
        };
        *s.calls.entry(format!("rest:{call}")).or_default() += 1;
        if let Some(found) = s.rest_revisions(&repo, rest, &query) {
            return match found {
                Some(v) => ResponseTemplate::new(200).set_body_json(v),
                None => not_found(),
            };
        }
        if let Some(branch) = rest.strip_prefix("git/ref/heads/") {
            return match s.git.head(&repo, &decode(branch)) {
                Some(sha) => ResponseTemplate::new(200)
                    .set_body_json(json!({"ref": format!("refs/heads/{branch}"), "object": {"sha": sha, "type": "commit"}})),
                None => not_found(),
            };
        }
        if let Some(sha) = rest.strip_prefix("git/trees/") {
            let Some(commit) = s.git.resolve(&repo, &decode(sha)) else {
                return not_found();
            };
            let tree = s.git.commits[&commit].tree.clone();
            let mut entries = Vec::new();
            let mut folders = std::collections::BTreeSet::new();
            for (path, blob) in &tree {
                let mut at = 0;
                while let Some(i) = path[at..].find('/') {
                    folders.insert(path[..at + i].to_owned());
                    at += i + 1;
                }
                let size = s.git.blobs[blob].len();
                entries.push(json!({"path": path, "type": "blob", "mode": "100644", "sha": blob, "size": size}));
            }
            for f in folders {
                entries.push(json!({"path": f, "type": "tree", "mode": "040000", "sha": oid(f.as_bytes())}));
            }
            return ResponseTemplate::new(200)
                .set_body_json(json!({"sha": commit, "truncated": false, "tree": entries}));
        }
        if let Some(rest) = rest.strip_prefix("contents") {
            let file = decode(rest.trim_start_matches('/'));
            let reference = query.get("ref").cloned().unwrap_or_else(|| s.git.default_branch(&repo));
            let Some(commit) = s.git.resolve(&repo, &reference) else {
                return not_found();
            };
            let tree = s.git.commits[&commit].tree.clone();
            if let Some(blob) = tree.get(&file) {
                let bytes = &s.git.blobs[blob];
                let b64 = base64::engine::general_purpose::STANDARD;
                let name = file.rsplit('/').next().unwrap_or(&file);
                return ResponseTemplate::new(200).set_body_json(json!({"type": "file", "name": name,
                    "path": file, "sha": blob, "size": bytes.len(), "encoding": "base64",
                    "content": b64.encode(bytes)}));
            }
            let prefix = match file.is_empty() {
                true => String::new(),
                false => format!("{file}/"),
            };
            let mut seen = std::collections::BTreeMap::new();
            for (path, blob) in &tree {
                let Some(rest) = path.strip_prefix(&prefix) else { continue };
                match rest.split_once('/') {
                    Some((folder, _)) => {
                        seen.entry(folder.to_owned()).or_insert_with(|| json!({"type": "dir",
                            "name": folder, "path": format!("{prefix}{folder}"), "sha": oid(folder.as_bytes()), "size": 0}));
                    }
                    None => {
                        let size = s.git.blobs[blob].len();
                        seen.insert(rest.to_owned(), json!({"type": "file", "name": rest,
                            "path": path, "sha": blob, "size": size}));
                    }
                }
            }
            if seen.is_empty() {
                return not_found();
            }
            return ResponseTemplate::new(200).set_body_json(Value::Array(seen.into_values().collect()));
        }
        not_found()
    }
}
