//! What review revisions read of the fake's git model (plan 16 §4.3): merge bases, the compare
//! API and `pulls/{n}/files` with patches, blobs by REST and by `BlobsAt`, and the pushes,
//! force pushes, rebases and base changes tests make on a review pull request's branch.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use base64::Engine;
use chrono::{DateTime, Utc};
use circular_types::diff::{DiffOptions, LineDiff, OpTag, Text, is_binary};
use serde_json::{Value, json};

use super::super::{FakeGitHub, State};
use super::{Git, TEXT_LIMIT};

/// GitHub's compare file limit.
const COMPARE_LIMIT: usize = 300;

impl Git {
    /// The tip of `branch` in `repo`, without creating the repo's first commit.
    pub(in crate::fake) fn tip(&self, repo: &str, branch: &str) -> Option<&String> {
        self.branches.get(&(repo.to_owned(), branch.to_owned()))
    }

    /// When `commit` was made, if GitHub still serves it.
    pub(in crate::fake) fn commit_date(&self, commit: &str) -> Option<DateTime<Utc>> {
        if self.gone.contains(commit) {
            return None;
        }
        Some(self.commits.get(commit)?.date)
    }

    /// A commit or branch GitHub still serves.
    fn served(&mut self, repo: &str, reference: &str) -> Option<String> {
        self.resolve(repo, reference).filter(|c| !self.gone.contains(c))
    }

    /// Every commit `commit` descends from, itself included, nearest first.
    fn ancestors(&self, commit: &str) -> Vec<String> {
        let mut seen = Vec::new();
        let mut queue = std::collections::VecDeque::from([commit.to_owned()]);
        while let Some(c) = queue.pop_front() {
            if seen.contains(&c) {
                continue;
            }
            if let Some(found) = self.commits.get(&c) {
                queue.extend(found.parents.iter().cloned());
            }
            seen.push(c);
        }
        seen
    }

    /// The nearest common ancestor of `a` and `b`.
    pub(super) fn merge_base(&self, a: &str, b: &str) -> Option<String> {
        let of_a = self.ancestors(a);
        self.ancestors(b).into_iter().find(|c| of_a.contains(c))
    }

    /// Creates `head` from `base` in `repo`, with one commit adding `file`, as someone opening a
    /// pull request does. Returns the base and head tips.
    pub(in crate::fake) fn start_branch(
        &mut self,
        repo: &str,
        base: &str,
        head: &str,
        file: (&str, &str),
    ) -> (String, String) {
        let default = self.default_branch(repo);
        let base_tip = match self.head(repo, base) {
            Some(tip) => tip,
            None => {
                let tip = self.head(repo, &default).expect("default branch");
                self.branches.insert((repo.to_owned(), base.to_owned()), tip.clone());
                tip
            }
        };
        if self.head(repo, head).is_none() {
            self.branches.insert((repo.to_owned(), head.to_owned()), base_tip.clone());
        }
        let additions = [(file.0.to_owned(), file.1.as_bytes().to_vec())];
        let head_tip = self
            .commit(repo, head, None, &additions, &[], &format!("Add {}", file.0), "someone")
            .expect("commit");
        (base_tip, head_tip)
    }

    /// `tree` with `changes` applied: a path with text is written, one with `None` removed.
    fn apply(&mut self, mut tree: BTreeMap<String, String>, changes: &[(&str, Option<&str>)]) -> BTreeMap<String, String> {
        for (path, text) in changes {
            match text {
                Some(t) => {
                    let blob = self.blob(t.as_bytes());
                    tree.insert((*path).to_owned(), blob);
                }
                None => {
                    tree.remove(*path);
                }
            }
        }
        tree
    }

    /// The files that differ from `from` to `to`, as GitHub lists them: sorted by path, a
    /// removed and an added path with the same blob paired as a rename, each with its counts and
    /// a patch unless binary.
    fn changes(&self, from: &str, to: &str) -> Vec<Value> {
        let old = &self.commits[from].tree;
        let new = &self.commits[to].tree;
        let mut removed: Vec<(&String, &String)> =
            old.iter().filter(|(p, _)| !new.contains_key(*p)).collect();
        let mut out: BTreeMap<String, Value> = BTreeMap::new();
        for (path, blob) in new {
            match old.get(path) {
                Some(was) if was == blob => {}
                Some(was) => {
                    out.insert(path.clone(), self.entry(path, None, "modified", Some(was), Some(blob)));
                }
                None => match removed.iter().position(|(_, b)| *b == blob) {
                    Some(at) => {
                        let (from_path, _) = removed.remove(at);
                        out.insert(
                            path.clone(),
                            self.entry(path, Some(from_path), "renamed", Some(blob), Some(blob)),
                        );
                    }
                    None => {
                        out.insert(path.clone(), self.entry(path, None, "added", None, Some(blob)));
                    }
                },
            }
        }
        for (path, blob) in removed {
            out.insert(path.clone(), self.entry(path, None, "removed", Some(blob), None));
        }
        out.into_values().collect()
    }

    fn entry(&self, path: &str, previous: Option<&str>, status: &str, old: Option<&String>, new: Option<&String>) -> Value {
        let bytes = |b: Option<&String>| b.map_or(&[][..], |b| self.blobs[b].as_slice());
        let (old_bytes, new_bytes) = (bytes(old), bytes(new));
        let mut v = json!({"filename": path, "status": status,
            "sha": new.or(old).cloned().unwrap_or_default(),
            "additions": 0, "deletions": 0, "changes": 0});
        if let Some(p) = previous {
            v["previous_filename"] = json!(p);
        }
        if is_binary(old_bytes) || is_binary(new_bytes) || old == new {
            return v;
        }
        let (patch, additions, deletions) =
            patch(&String::from_utf8_lossy(old_bytes), &String::from_utf8_lossy(new_bytes));
        v["patch"] = json!(patch);
        v["additions"] = json!(additions);
        v["deletions"] = json!(deletions);
        v["changes"] = json!(additions + deletions);
        v
    }
}

/// A unified diff of `old` to `new` with three lines of context, and its added and removed
/// line counts.
fn patch(old: &str, new: &str) -> (String, usize, usize) {
    let (o, n) = (Text::new(old), Text::new(new));
    let diff = LineDiff::new(&o, &n, &DiffOptions::default());
    let (additions, deletions) = diff.stats();
    let mut out = String::new();
    let start = |r: &std::ops::Range<usize>| if r.is_empty() { r.start } else { r.start + 1 };
    for h in diff.hunks(3) {
        let _ = writeln!(out, "@@ -{},{} +{},{} @@", start(&h.old), h.old.len(), start(&h.new), h.new.len());
        for op in &h.ops {
            if op.tag == OpTag::Equal {
                for i in op.old.clone() {
                    let _ = writeln!(out, " {}", o.line(i));
                }
                continue;
            }
            for i in op.old.clone() {
                let _ = writeln!(out, "-{}", o.line(i));
            }
            for i in op.new.clone() {
                let _ = writeln!(out, "+{}", n.line(i));
            }
        }
    }
    (out, additions, deletions)
}

impl FakeGitHub {
    /// Pushes `changes` onto a review pull request's head branch as a new commit: a path with
    /// text is written, one with `None` deleted. Returns the head before and after, for
    /// [`Self::synchronize_payload`].
    pub fn push_pr(&self, pull: &str, changes: &[(&str, Option<&str>)]) -> (String, String) {
        let mut s = self.lock();
        let before = s.pr.pulls[pull].head_oid.clone();
        let tree = s.git.commits[&before].tree.clone();
        let tree = s.git.apply(tree, changes);
        let after = s.git.new_commit(tree, "Push", "someone", vec![before.clone()]);
        s.move_head(pull, &after, false);
        (before, after)
    }

    /// Force-pushes a rewrite of the head branch: the head's tree with `changes`, as one commit
    /// on the head's merge base, so the old head is no longer an ancestor. GitHub records a
    /// `HeadRefForcePushedEvent`.
    pub fn force_push_pr(&self, pull: &str, changes: &[(&str, Option<&str>)]) -> (String, String) {
        let mut s = self.lock();
        let before = s.pr.pulls[pull].head_oid.clone();
        let base_tip = s.base_tip(pull);
        let fork = s.git.merge_base(&base_tip, &before).expect("merge base");
        let tree = s.git.commits[&before].tree.clone();
        let tree = s.git.apply(tree, changes);
        let after = s.git.new_commit(tree, "Rewrite", "someone", vec![fork]);
        s.move_head(pull, &after, true);
        (before, after)
    }

    /// Rebases the head branch onto its base's tip: the head's changes since its merge base,
    /// replayed as one commit. Recorded as a force push.
    pub fn rebase_pr(&self, pull: &str) -> (String, String) {
        let mut s = self.lock();
        let before = s.pr.pulls[pull].head_oid.clone();
        let base_tip = s.base_tip(pull);
        let fork = s.git.merge_base(&base_tip, &before).expect("merge base");
        let (fork_tree, head_tree) = (s.git.commits[&fork].tree.clone(), s.git.commits[&before].tree.clone());
        let mut tree = s.git.commits[&base_tip].tree.clone();
        for (path, blob) in &head_tree {
            if fork_tree.get(path) != Some(blob) {
                tree.insert(path.clone(), blob.clone());
            }
        }
        for path in fork_tree.keys().filter(|p| !head_tree.contains_key(*p)) {
            tree.remove(path);
        }
        let after = s.git.new_commit(tree, "Rebase", "someone", vec![base_tip]);
        s.move_head(pull, &after, true);
        (before, after)
    }

    /// Points a review pull request at another base branch, created from the default branch if
    /// it doesn't exist. Returns the old base's name, for [`Self::base_changed_payload`].
    pub fn retarget_pr(&self, pull: &str, base: &str) -> String {
        let mut s = self.lock();
        let repo = s.pr.pulls[pull].repo.clone();
        if s.git.head(&repo, base).is_none() {
            let default = s.git.default_branch(&repo);
            let tip = s.git.head(&repo, &default).expect("default branch");
            s.git.branches.insert((repo.clone(), base.to_owned()), tip);
        }
        let now = s.tick();
        let p = s.pr.pulls.get_mut(pull).expect("pull request");
        p.updated_at = now;
        std::mem::replace(&mut p.base, base.to_owned())
    }

    /// Makes GitHub stop serving `commit`, as garbage collection does after a force push.
    pub fn forget_commit(&self, commit: &str) {
        self.lock().git.gone.insert(commit.to_owned());
    }

    /// Lowers how many files the compare API lists, so a test can pass the limit cheaply.
    pub fn set_compare_limit(&self, n: usize) {
        self.lock().git.compare_limit = Some(n);
    }

    /// A `pull_request.synchronize` delivery's payload, from `before` to `after`.
    pub fn synchronize_payload(&self, pull: &str, before: &str, after: &str) -> Value {
        let mut v = self.pr_payload(pull, "synchronize");
        v["before"] = json!(before);
        v["after"] = json!(after);
        v
    }

    /// A `pull_request.edited` delivery's payload after its base changed from `from`.
    pub fn base_changed_payload(&self, pull: &str, from: &str) -> Value {
        let mut v = self.pr_payload(pull, "edited");
        v["changes"] = json!({"base": {"ref": {"from": from}, "sha": {"from": ""}}});
        v
    }
}

impl State {
    /// The paths a review pull request changes, from its merge base to its head, as its
    /// `files` connection lists them.
    pub(in crate::fake) fn pr_paths(&mut self, pull: &str) -> Vec<String> {
        let head = self.pr.pulls[pull].head_oid.clone();
        let base_tip = self.base_tip(pull);
        let Some(fork) = self.git.merge_base(&base_tip, &head) else {
            return Vec::new();
        };
        self.git
            .changes(&fork, &head)
            .iter()
            .filter_map(|f| f["filename"].as_str().map(str::to_owned))
            .collect()
    }

    /// The tip of a review pull request's base branch.
    fn base_tip(&mut self, pull: &str) -> String {
        let p = &self.pr.pulls[pull];
        let (repo, base) = (p.repo.clone(), p.base.clone());
        self.git.head(&repo, &base).expect("base branch")
    }

    /// After a commit to `branch` of `repo`, moves the head of each open review pull request
    /// whose head is that branch, as a push does (plan 16 §9.6).
    pub(in crate::fake) fn branch_moved(&mut self, repo: &str, branch: &str, commit: &str) {
        let pulls: Vec<String> = self
            .pr
            .pulls
            .iter()
            .filter(|(_, p)| {
                p.state == "OPEN" && p.head == branch && p.head_repo.as_deref() == Some(repo)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for pull in pulls {
            self.move_head(&pull, commit, false);
        }
    }

    /// Merges a review pull request's head into its base branch with a merge commit by
    /// `author`; squash and rebase land the same tree.
    pub(in crate::fake) fn merge_pr_head(&mut self, pull: &str, author: &str) {
        let base_tip = self.base_tip(pull);
        let p = &self.pr.pulls[pull];
        let (repo, base, head) = (p.repo.clone(), p.base.clone(), p.head_oid.clone());
        let tree = self.git.commits[&head].tree.clone();
        let message = format!("Merge pull request #{}", p.number);
        let commit = self
            .git
            .new_commit(tree, &message, author, vec![base_tip, head]);
        self.git.branches.insert((repo, base), commit);
    }

    /// Moves a review pull request's head to `commit`, recounting its files as GitHub does.
    pub(in crate::fake) fn move_head(&mut self, pull: &str, commit: &str, forced: bool) {
        let now = self.tick();
        let base_tip = self.base_tip(pull);
        let p = &self.pr.pulls[pull];
        let (repo, branch, before) = (p.repo.clone(), p.head.clone(), p.head_oid.clone());
        self.git.branches.insert((repo, branch), commit.to_owned());
        let fork = self.git.merge_base(&base_tip, commit).expect("merge base");
        let files = self.git.changes(&fork, commit);
        // GitHub resets viewed marks on the files a push changes.
        let pushed: Vec<String> = self
            .git
            .changes(&before, commit)
            .iter()
            .filter_map(|f| f["filename"].as_str().map(str::to_owned))
            .collect();
        self.pr.dismiss_viewed(pull, &pushed);
        let count = |k: &str| files.iter().map(|f| f[k].as_u64().unwrap_or(0)).sum::<u64>();
        let p = self.pr.pulls.get_mut(pull).expect("pull request");
        p.head_oid = commit.to_owned();
        p.base_oid = base_tip;
        p.changed_files = u32::try_from(files.len()).unwrap_or(u32::MAX);
        p.additions = u32::try_from(count("additions")).unwrap_or(u32::MAX);
        p.deletions = u32::try_from(count("deletions")).unwrap_or(u32::MAX);
        p.updated_at = now;
        if forced {
            self.pr.force_pushes.push((pull.to_owned(), before, commit.to_owned(), now));
        }
    }

    /// `BlobsAt`: each alias `b{i}` looks up `$p{i}` (`commit:path`) or `$o{i}` (an oid) in the
    /// repo `$repo`.
    pub(in crate::fake) fn answer_blobs(&mut self, vars: &Value) -> Value {
        *self.calls.entry("BlobsAt".into()).or_default() += 1;
        let repo = vars["repo"].as_str().unwrap_or_default().to_owned();
        if !self.repos.contains_key(&repo) {
            return json!({"node": null});
        }
        let limit = self.git.text_limit.unwrap_or(TEXT_LIMIT);
        let mut node = json!({"__typename": "Repository"});
        for i in 0.. {
            let blob = if let Some(expr) = vars[format!("p{i}")].as_str() {
                expr.split_once(':').and_then(|(commit, path)| {
                    let commit = self.git.served(&repo, commit)?;
                    self.git.commits[&commit].tree.get(path).cloned()
                })
            } else if let Some(oid) = vars[format!("o{i}")].as_str() {
                self.git.blobs.contains_key(oid).then(|| oid.to_owned())
            } else {
                break;
            };
            node[format!("b{i}")] = match blob {
                Some(oid) => {
                    let bytes = &self.git.blobs[&oid];
                    let binary = is_binary(bytes);
                    let truncated = bytes.len() > limit;
                    let text = (!binary)
                        .then(|| String::from_utf8_lossy(&bytes[..bytes.len().min(limit)]).into_owned());
                    json!({"oid": oid, "byteSize": bytes.len(), "isBinary": binary,
                        "text": text, "isTruncated": truncated})
                }
                None => Value::Null,
            };
        }
        json!({"node": node})
    }

    /// The REST reads of revisions: `compare/{base}...{head}`, `pulls/{n}/files` and
    /// `git/blobs/{oid}`, with `rest` the path after `repos/{owner}/{name}/`. `None` for a path
    /// it isn't; `Some(None)` when there is nothing there.
    pub(in crate::fake) fn rest_revisions(
        &mut self,
        repo: &str,
        rest: &str,
        query: &std::collections::HashMap<String, String>,
    ) -> Option<Option<Value>> {
        if let Some(range) = rest.strip_prefix("compare/") {
            let range = super::decode(range);
            return Some((|| {
                let (base, head) = range.split_once("...")?;
                let (base, head) = (self.git.served(repo, base)?, self.git.served(repo, head)?);
                let fork = self.git.merge_base(&base, &head)?;
                let status = match (fork == base, fork == head) {
                    (true, true) => "identical",
                    (true, false) => "ahead",
                    (false, true) => "behind",
                    (false, false) => "diverged",
                };
                let mut files = self.git.changes(&fork, &head);
                files.truncate(self.git.compare_limit.unwrap_or(COMPARE_LIMIT));
                Some(json!({"status": status, "base_commit": {"sha": base},
                    "merge_base_commit": {"sha": fork}, "files": files}))
            })());
        }
        if let Some(blob) = rest.strip_prefix("git/blobs/") {
            return Some(self.git.blobs.get(blob).map(|bytes| {
                json!({"sha": blob, "size": bytes.len(), "encoding": "base64",
                    "content": base64::engine::general_purpose::STANDARD.encode(bytes)})
            }));
        }
        let number = rest.strip_prefix("pulls/")?.strip_suffix("/files")?.parse::<u64>().ok()?;
        Some((|| {
            let pull = self
                .pr
                .pulls
                .iter()
                .find(|(_, p)| p.repo == repo && p.number == number)
                .map(|(id, _)| id.clone())?;
            let head = self.pr.pulls[&pull].head_oid.clone();
            let base_tip = self.base_tip(&pull);
            let fork = self.git.merge_base(&base_tip, &head)?;
            let files = self.git.changes(&fork, &head);
            let per: usize = query.get("per_page").and_then(|p| p.parse().ok()).unwrap_or(30);
            let page: usize = query.get("page").and_then(|p| p.parse().ok()).unwrap_or(1);
            let page: Vec<Value> = files.into_iter().skip(per * (page - 1)).take(per).collect();
            Some(Value::Array(page))
        })())
    }
}
