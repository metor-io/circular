//! Webhook deliveries: signature checks, and what each delivery asks sync to refetch (D67).
//!
//! A delivery is only a signal. Sync never trusts its payload beyond the ids that say what to
//! refetch, so a missed or reordered delivery costs a refetch, never a wrong value.

use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::error::GitHubError;
use crate::secret::Secret;

/// The App's webhook secret.
#[derive(Clone, Debug)]
pub struct WebhookSecret(Secret);

impl WebhookSecret {
    /// Wraps the secret configured on the App.
    pub fn new(secret: impl Into<String>) -> Self {
        Self(Secret::new(secret.into().trim().to_owned()))
    }

    /// Checks `X-Hub-Signature-256` (`sha256=<hex>`) against `body`, in constant time.
    pub fn verify(&self, signature: &str, body: &[u8]) -> Result<(), GitHubError> {
        let hex = signature
            .strip_prefix("sha256=")
            .ok_or(GitHubError::SignatureInvalid)?;
        let given = hex::decode(hex).map_err(|_| GitHubError::SignatureInvalid)?;
        let expected = self.sign_raw(body);
        if bool::from(expected.as_slice().ct_eq(&given)) {
            Ok(())
        } else {
            Err(GitHubError::SignatureInvalid)
        }
    }

    /// The `X-Hub-Signature-256` value for `body`, as GitHub sends it.
    pub fn sign(&self, body: &[u8]) -> String {
        format!("sha256={}", hex::encode(self.sign_raw(body)))
    }

    fn sign_raw(&self, body: &[u8]) -> Vec<u8> {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.0.expose().as_bytes())
            .expect("HMAC takes keys of any length");
        mac.update(body);
        mac.finalize().into_bytes().to_vec()
    }
}

/// Something to refetch, named by GitHub node id (plan 02 §5.2).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Signal {
    Issue(String),
    /// An issue moved to another repo: GitHub gave it a new node (D60, plan 02 §5.5).
    Transferred {
        old: String,
        new: String,
    },
    /// A Project item, with its Project so sync can find the workspace.
    Item {
        item: String,
        project: String,
    },
    Comment(String),
    /// All of an issue's comments, after one was deleted.
    Comments(String),
    /// A Project's definition: fields, options, iterations.
    Project(String),
    Repo(String),
    /// A Project's board order.
    Order(String),
    /// The issues carrying a label, which embed it.
    Label(String),
    /// The issues in a milestone, which embed it.
    Milestone(String),
    /// A team's members, by the team's node id.
    Team(String),
    /// A user left the organization: every team's members need checking.
    OrgMember(String),
    /// A user revoked the App's authorization, by user node id: their token and sessions go.
    AuthorizationRevoked(String),
    /// A repo's documents (plan 14), by repo node id: a push to its default branch or a
    /// review branch, or a change to a review's pull request, reviews or checks.
    Docs(String),
    /// A pull request, with its repo so the inbox can check scope (plan 16 §4.1).
    Pull { pull: String, repo: String },
    /// A pull request's reviews, review threads and review comments.
    PullThreads { pull: String, repo: String },
    /// The pull requests a check or status is about: by number in `repo`, or, when GitHub
    /// names none (a fork's head), by head commit. Refetched after a longer wait, since CI
    /// sends bursts (gap-fill 7).
    Checks {
        repo: String,
        numbers: Vec<u64>,
        sha: Option<String>,
    },
    /// A base branch's merge queue, by repo and branch name.
    MergeQueue { repo: String, branch: String },
    /// A pull request's head to record as a revision (plan 16 §4.3): after a push, or after
    /// its base branch changed.
    Revision {
        pull: String,
        repo: String,
        head: String,
        cause: RevisionCause,
    },
}

/// Why a pull request has a new revision.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RevisionCause {
    /// `pull_request.synchronize`, with the head before the push.
    Push { before: String },
    /// `pull_request.edited` with `changes.base`.
    BaseChanged,
}

/// A parsed delivery.
#[derive(Clone, Debug, PartialEq)]
pub struct Delivery {
    /// `X-GitHub-Delivery`.
    pub id: String,
    /// `X-GitHub-Event`.
    pub event: String,
    pub payload: Value,
}

impl Delivery {
    /// Parses a delivery's headers and body. The signature must be checked first.
    pub fn new(id: &str, event: &str, body: &[u8]) -> Result<Self, GitHubError> {
        if id.is_empty() || event.is_empty() {
            return Err(GitHubError::BadPayload("missing delivery headers".into()));
        }
        let payload =
            serde_json::from_slice(body).map_err(|e| GitHubError::BadPayload(e.to_string()))?;
        Ok(Self {
            id: id.to_owned(),
            event: event.to_owned(),
            payload,
        })
    }

    /// The delivery's action, if it has one.
    pub fn action(&self) -> Option<&str> {
        self.payload.get("action")?.as_str()
    }

    /// The App installation the delivery is for.
    pub fn installation(&self) -> Option<u64> {
        self.payload.get("installation")?.get("id")?.as_u64()
    }

    /// The node id of the user who triggered the delivery.
    pub fn sender(&self) -> Option<&str> {
        self.payload.get("sender")?.get("node_id")?.as_str()
    }

    /// What to refetch. Events sync doesn't follow yield nothing, and so do Project items that
    /// hold pull requests or drafts (D69); pull requests come by repo instead (D149).
    pub fn signals(&self) -> Vec<Signal> {
        let p = &self.payload;
        let id = |ptr: &str| {
            p.pointer(ptr)
                .and_then(|v| v.get("node_id")?.as_str())
                .map(str::to_owned)
        };
        let issue = |ptr: &str| id(ptr).map(Signal::Issue);
        let repo = id("/repository");
        let pull = |pull: Option<String>| {
            Some(Signal::Pull { pull: pull?, repo: repo.clone()? })
        };
        let threads = |pull: Option<String>| {
            Some(Signal::PullThreads { pull: pull?, repo: repo.clone()? })
        };
        let queue = |base: Option<&Value>| {
            let base = base?.as_str()?;
            Some(Signal::MergeQueue {
                repo: repo.clone()?,
                branch: base.strip_prefix("refs/heads/").unwrap_or(base).to_owned(),
            })
        };
        // A check run or suite names its pull requests by number; a fork's names none.
        let checks = |ptr: &str| {
            let run = p.pointer(ptr)?;
            let numbers = run
                .get("pull_requests")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|pr| pr.get("number")?.as_u64())
                .collect();
            Some(Signal::Checks {
                repo: repo.clone()?,
                numbers,
                sha: run.get("head_sha").and_then(Value::as_str).map(str::to_owned),
            })
        };
        let signals: Vec<Option<Signal>> = match self.event.as_str() {
            "issues" if self.action() == Some("transferred") => {
                vec![
                    id("/issue")
                        .zip(id("/changes/new_issue"))
                        .map(|(old, new)| Signal::Transferred { old, new }),
                ]
            }
            "issues" => vec![issue("/issue")],
            // `issue_comment` fires for PR conversation comments too (D163); `issue` is then
            // the pull request.
            "issue_comment" if p.pointer("/issue/pull_request").is_some() => {
                let pull = pull(id("/issue"));
                if self.action() == Some("deleted") {
                    vec![id("/issue").map(Signal::Comments), pull]
                } else {
                    vec![id("/comment").map(Signal::Comment), pull]
                }
            }
            "issue_comment" if self.action() == Some("deleted") => {
                vec![id("/issue").map(Signal::Comments), issue("/issue")]
            }
            "issue_comment" => vec![id("/comment").map(Signal::Comment), issue("/issue")],
            "sub_issues" => vec![issue("/parent_issue"), issue("/sub_issue")],
            "issue_dependencies" => vec![issue("/blocked_issue"), issue("/blocking_issue")],
            "projects_v2_item" => {
                let item = p.get("projects_v2_item");
                let field = |k: &str| item.and_then(|i| i.get(k)?.as_str()).map(str::to_owned);
                if field("content_type").as_deref() != Some("Issue") {
                    return Vec::new();
                }
                let project = field("project_node_id");
                let mut v = vec![
                    field("node_id")
                        .zip(project.clone())
                        .map(|(item, project)| Signal::Item { item, project }),
                ];
                if self.action() == Some("reordered") {
                    v.push(project.map(Signal::Order));
                }
                v
            }
            "projects_v2" => vec![id("/projects_v2").map(Signal::Project)],
            "repository" => vec![id("/repository").map(Signal::Repo)],
            "label" => vec![id("/label").map(Signal::Label)],
            "milestone" => vec![id("/milestone").map(Signal::Milestone)],
            "membership" | "team" => vec![id("/team").map(Signal::Team)],
            "organization" if self.action() == Some("member_removed") => {
                vec![id("/membership/user").map(Signal::OrgMember)]
            }
            "github_app_authorization" if self.action() == Some("revoked") => {
                vec![id("/sender").map(Signal::AuthorizationRevoked)]
            }
            "push" => {
                let pushed = p.get("ref").and_then(Value::as_str).unwrap_or_default();
                let default = p
                    .pointer("/repository/default_branch")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let ours = pushed == format!("refs/heads/{default}")
                    || pushed
                        .strip_prefix("refs/heads/")
                        .is_some_and(|b| b.starts_with(circular_types::document::REVIEW_PREFIX));
                vec![id("/repository").filter(|_| ours).map(Signal::Docs)]
            }
            "pull_request" | "pull_request_review" | "check_suite" => {
                let head = p
                    .pointer("/pull_request/head/ref")
                    .or_else(|| p.pointer("/check_suite/head_branch"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let ours = head.starts_with(circular_types::document::REVIEW_PREFIX);
                let mut v = vec![id("/repository").filter(|_| ours).map(Signal::Docs)];
                match self.event.as_str() {
                    "pull_request" => {
                        v.push(pull(id("/pull_request")));
                        if matches!(self.action(), Some("enqueued" | "dequeued")) {
                            v.push(queue(p.pointer("/pull_request/base/ref")));
                        }
                        let text = |ptr: &str| p.pointer(ptr).and_then(Value::as_str).map(str::to_owned);
                        let cause = match self.action() {
                            Some("synchronize") => text("/before").map(|before| RevisionCause::Push { before }),
                            Some("edited") if p.pointer("/changes/base").is_some() => {
                                Some(RevisionCause::BaseChanged)
                            }
                            _ => None,
                        };
                        let head = match self.action() {
                            Some("synchronize") => text("/after"),
                            _ => text("/pull_request/head/sha"),
                        };
                        v.push((|| {
                            Some(Signal::Revision {
                                pull: id("/pull_request")?,
                                repo: repo.clone()?,
                                head: head?,
                                cause: cause?,
                            })
                        })());
                    }
                    "pull_request_review" => {
                        v.push(pull(id("/pull_request")));
                        v.push(threads(id("/pull_request")));
                    }
                    _ => v.push(checks("/check_suite")),
                }
                v
            }
            "pull_request_review_comment" | "pull_request_review_thread" => {
                vec![threads(id("/pull_request"))]
            }
            "check_run" => vec![checks("/check_run")],
            "status" => vec![
                repo.clone()
                    .zip(p.get("sha").and_then(Value::as_str))
                    .map(|(repo, sha)| Signal::Checks {
                        repo,
                        numbers: Vec::new(),
                        sha: Some(sha.to_owned()),
                    }),
            ],
            "merge_group" => vec![queue(p.pointer("/merge_group/base_ref"))],
            _ => vec![],
        };
        signals.into_iter().flatten().collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn signature_roundtrip_and_tamper() {
        let s = WebhookSecret::new("It's a Secret to Everybody\n");
        let body = b"Hello, World!";
        // GitHub's documented example.
        let sig = "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";
        assert_eq!(s.sign(body), sig);
        s.verify(sig, body).unwrap();
        assert!(s.verify(sig, b"Hello, World?").is_err());
        assert!(s.verify("sha1=abc", body).is_err());
        assert!(s.verify("sha256=zz", body).is_err());
        assert!(s.verify(&sig[..20], body).is_err());
    }

    fn delivery(event: &str, payload: Value) -> Delivery {
        Delivery::new("d1", event, payload.to_string().as_bytes()).unwrap()
    }

    fn issue(id: &str) -> Signal {
        Signal::Issue(id.into())
    }

    #[test]
    fn issue_and_comment_signals() {
        let d = delivery(
            "issues",
            json!({"action": "edited", "issue": {"node_id": "I_1"},
            "installation": {"id": 7}, "sender": {"node_id": "U_1"}}),
        );
        assert_eq!(d.signals(), [issue("I_1")]);
        assert_eq!(d.installation(), Some(7));
        assert_eq!(d.sender(), Some("U_1"));

        let d = delivery(
            "issues",
            json!({"action": "deleted", "issue": {"node_id": "I_1"}}),
        );
        assert_eq!(d.signals(), [issue("I_1")]);

        let d = delivery(
            "issues",
            json!({"action": "transferred", "issue": {"node_id": "I_1"},
            "changes": {"new_issue": {"node_id": "I_2"}}}),
        );
        assert_eq!(
            d.signals(),
            [Signal::Transferred {
                old: "I_1".into(),
                new: "I_2".into()
            }]
        );

        let d = delivery(
            "issue_comment",
            json!({"action": "created",
            "issue": {"node_id": "I_1"}, "comment": {"node_id": "IC_1"}}),
        );
        assert_eq!(d.signals(), [Signal::Comment("IC_1".into()), issue("I_1")]);

        let d = delivery(
            "issue_comment",
            json!({"action": "deleted",
            "issue": {"node_id": "I_1"}, "comment": {"node_id": "IC_1"}}),
        );
        assert_eq!(d.signals(), [Signal::Comments("I_1".into()), issue("I_1")]);

        let d = delivery(
            "issue_comment",
            json!({"action": "created",
            "issue": {"node_id": "PR_1", "pull_request": {}}, "comment": {"node_id": "IC_1"},
            "repository": {"node_id": "R_1"}}),
        );
        assert_eq!(d.signals(), [Signal::Comment("IC_1".into()), pull("PR_1")]);
    }

    fn pull(id: &str) -> Signal {
        Signal::Pull {
            pull: id.into(),
            repo: "R_1".into(),
        }
    }

    #[test]
    fn revision_signals() {
        let d = delivery(
            "pull_request",
            json!({"action": "synchronize", "before": "b1", "after": "a2",
            "repository": {"node_id": "R_1"},
            "pull_request": {"node_id": "PR_1", "head": {"ref": "fix", "sha": "a2"}, "base": {"ref": "main"}}}),
        );
        let revision = |head: &str, cause| Signal::Revision {
            pull: "PR_1".into(),
            repo: "R_1".into(),
            head: head.into(),
            cause,
        };
        assert_eq!(
            d.signals(),
            [pull("PR_1"), revision("a2", RevisionCause::Push { before: "b1".into() })]
        );
        let d = delivery(
            "pull_request",
            json!({"action": "edited", "changes": {"base": {"ref": {"from": "main"}}},
            "repository": {"node_id": "R_1"},
            "pull_request": {"node_id": "PR_1", "head": {"ref": "fix", "sha": "a2"}, "base": {"ref": "next"}}}),
        );
        assert_eq!(d.signals(), [pull("PR_1"), revision("a2", RevisionCause::BaseChanged)]);
        let d = delivery(
            "pull_request",
            json!({"action": "edited", "changes": {"title": {"from": "x"}},
            "repository": {"node_id": "R_1"},
            "pull_request": {"node_id": "PR_1", "head": {"ref": "fix", "sha": "a2"}, "base": {"ref": "main"}}}),
        );
        assert_eq!(d.signals(), [pull("PR_1")]);
    }
    #[test]
    fn pull_request_signals() {
        let pr = |event: &str, action: &str| {
            delivery(
                event,
                json!({"action": action, "repository": {"node_id": "R_1"},
                "pull_request": {"node_id": "PR_1", "head": {"ref": "fix"}, "base": {"ref": "main"}}}),
            )
        };
        let threads = Signal::PullThreads {
            pull: "PR_1".into(),
            repo: "R_1".into(),
        };
        assert_eq!(pr("pull_request", "opened").signals(), [pull("PR_1")]);
        assert_eq!(
            pr("pull_request", "enqueued").signals(),
            [
                pull("PR_1"),
                Signal::MergeQueue {
                    repo: "R_1".into(),
                    branch: "main".into()
                }
            ]
        );
        assert_eq!(
            pr("pull_request_review", "submitted").signals(),
            [pull("PR_1"), threads.clone()]
        );
        assert_eq!(
            pr("pull_request_review_comment", "created").signals(),
            std::slice::from_ref(&threads)
        );
        assert_eq!(pr("pull_request_review_thread", "resolved").signals(), [threads]);
        let d = delivery(
            "check_run",
            json!({"action": "completed", "repository": {"node_id": "R_1"},
            "check_run": {"head_sha": "abc", "pull_requests": [{"number": 4}]}}),
        );
        let checks = |numbers: Vec<u64>| Signal::Checks {
            repo: "R_1".into(),
            numbers,
            sha: Some("abc".into()),
        };
        assert_eq!(d.signals(), [checks(vec![4])]);
        let d = delivery("status", json!({"sha": "abc", "repository": {"node_id": "R_1"}}));
        assert_eq!(d.signals(), [checks(Vec::new())]);
        let d = delivery(
            "merge_group",
            json!({"action": "checks_requested", "repository": {"node_id": "R_1"},
            "merge_group": {"base_ref": "refs/heads/main"}}),
        );
        let queue = Signal::MergeQueue {
            repo: "R_1".into(),
            branch: "main".into(),
        };
        assert_eq!(d.signals(), [queue]);
        // A document review branch keeps its docs signal too.
        let d = delivery(
            "pull_request",
            json!({"action": "closed", "repository": {"node_id": "R_1"},
            "pull_request": {"node_id": "PR_1", "head": {"ref": "circular/docs/x"}}}),
        );
        assert_eq!(d.signals(), [Signal::Docs("R_1".into()), pull("PR_1")]);
    }

    #[test]
    fn project_signals() {
        let item = |content: &str, action: &str| {
            delivery(
                "projects_v2_item",
                json!({"action": action, "projects_v2_item": {
                "node_id": "PVTI_1", "project_node_id": "PVT_1", "content_type": content}}),
            )
        };
        let it = Signal::Item {
            item: "PVTI_1".into(),
            project: "PVT_1".into(),
        };
        for action in [
            "created",
            "edited",
            "archived",
            "restored",
            "converted",
            "deleted",
        ] {
            assert_eq!(
                item("Issue", action).signals(),
                std::slice::from_ref(&it),
                "{action}"
            );
        }
        assert_eq!(
            item("Issue", "reordered").signals(),
            [it, Signal::Order("PVT_1".into())]
        );
        assert!(item("PullRequest", "edited").signals().is_empty());
        assert!(item("DraftIssue", "created").signals().is_empty());
        let d = delivery(
            "projects_v2",
            json!({"action": "edited", "projects_v2": {"node_id": "PVT_1"}}),
        );
        assert_eq!(d.signals(), [Signal::Project("PVT_1".into())]);
    }

    #[test]
    fn repo_label_milestone_signals() {
        for action in [
            "renamed",
            "transferred",
            "privatized",
            "publicized",
            "archived",
        ] {
            let d = delivery(
                "repository",
                json!({"action": action, "repository": {"node_id": "R_1"}}),
            );
            assert_eq!(d.signals(), [Signal::Repo("R_1".into())]);
        }
        let d = delivery(
            "label",
            json!({"action": "edited", "label": {"node_id": "LA_1"},
            "repository": {"node_id": "R_1"}}),
        );
        assert_eq!(d.signals(), [Signal::Label("LA_1".into())]);
        let d = delivery(
            "milestone",
            json!({"action": "closed", "milestone": {"node_id": "MI_1"}}),
        );
        assert_eq!(d.signals(), [Signal::Milestone("MI_1".into())]);
    }

    #[test]
    fn relationship_and_unknown_signals() {
        let d = delivery(
            "sub_issues",
            json!({"action": "sub_issue_added",
            "parent_issue": {"node_id": "I_1"}, "sub_issue": {"node_id": "I_2"}}),
        );
        assert_eq!(d.signals(), [issue("I_1"), issue("I_2")]);
        let d = delivery(
            "issue_dependencies",
            json!({"action": "blocked_by_added",
            "blocked_issue": {"node_id": "I_1"}, "blocking_issue": {"node_id": "I_3"}}),
        );
        assert_eq!(d.signals(), [issue("I_1"), issue("I_3")]);
        for event in [
            "star",
            "installation",
            "installation_repositories",
            "pull_request",
        ] {
            assert!(
                delivery(event, json!({"action": "created"}))
                    .signals()
                    .is_empty()
            );
        }
        assert!(Delivery::new("d", "issues", b"not json").is_err());
        assert!(Delivery::new("", "issues", b"{}").is_err());
    }

    #[test]
    fn access_signals() {
        let d = delivery(
            "membership",
            json!({"action": "removed", "scope": "team", "team": {"node_id": "T_1"},
            "member": {"node_id": "U_1"}}),
        );
        assert_eq!(d.signals(), [Signal::Team("T_1".into())]);
        let d = delivery(
            "team",
            json!({"action": "deleted", "team": {"node_id": "T_1"}}),
        );
        assert_eq!(d.signals(), [Signal::Team("T_1".into())]);
        let d = delivery(
            "organization",
            json!({"action": "member_removed",
            "membership": {"user": {"node_id": "U_1", "login": "a"}}}),
        );
        assert_eq!(d.signals(), [Signal::OrgMember("U_1".into())]);
        let d = delivery(
            "organization",
            json!({"action": "member_added", "membership": {"user": {"node_id": "U_1"}}}),
        );
        assert!(d.signals().is_empty());
        let d = delivery(
            "github_app_authorization",
            json!({"action": "revoked", "sender": {"node_id": "U_1"}}),
        );
        assert_eq!(d.signals(), [Signal::AuthorizationRevoked("U_1".into())]);
    }
}
