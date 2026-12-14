//! The smaller mirrored GitHub objects: repos, users, labels, milestones and comments (D58).

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{CommentId, LabelId, MilestoneId, RepoId, UserId};
use crate::object::spec;
use crate::pull::{CommentSubject, ReviewConfig, ReviewerKind};

/// A GitHub repository holding issues in some workspace's Project.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Repo {
    pub owner: String,
    pub name: String,
    /// `owner/name`s this repo was known by, newest first, from `repository.renamed` and
    /// `repository.transferred`. Metadata references to them still resolve (D60).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub former_names: Vec<String>,
    pub private: bool,
    pub archived: bool,
}
spec!(Repo, Repo, RepoId, unscoped);

impl Repo {
    /// `owner/name`, as issue references write it.
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }
}

/// A GitHub user or bot.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct User {
    pub login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub avatar_url: String,
    pub bot: bool,
    /// How the serving workspace classifies the user as a reviewer (D158). Derived when
    /// served, with the workspace's list of AI reviewers, and never stored: the store holds
    /// `Human`, so changing the list rewrites nothing. A client recomputes it with
    /// [`ReviewerKind::of`] when the list changes.
    #[serde(default, skip_serializing_if = "ReviewerKind::is_human")]
    pub reviewer: ReviewerKind,
}
spec!(User, User, UserId, unscoped);

impl User {
    /// Sets [`Self::reviewer`] by `reviews`, the serving workspace's review settings.
    pub fn classify(&mut self, reviews: Option<&ReviewConfig>) {
        let ai = reviews.map_or(&[][..], |r| r.ai_reviewers.as_slice());
        self.reviewer = ReviewerKind::of(self, ai);
    }

    /// The `Co-authored-by:` trailer naming the user, as commits Circular makes for people
    /// carry (plan 14, D160). GitHub's noreply address needs the user's numeric id, which is
    /// in their avatar URL. `noreply` is the address's domain: `users.noreply.github.com`, or
    /// `users.noreply.{host}` on GHES.
    pub fn co_author(&self, noreply: &str) -> String {
        let id = self
            .avatar_url
            .split("/u/")
            .nth(1)
            .map(|rest| rest.chars().take_while(char::is_ascii_digit).collect::<String>())
            .filter(|id| !id.is_empty());
        let email = match id {
            Some(id) => format!("{id}+{}@{noreply}", self.login),
            None => format!("{}@{noreply}", self.login),
        };
        let name = self.name.clone().unwrap_or_else(|| self.login.clone());
        format!("Co-authored-by: {name} <{email}>")
    }
}

/// A repository label.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Label {
    pub repo: RepoId,
    pub name: String,
    /// Hex RGB without `#`, as GitHub sends it.
    pub color: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}
spec!(Label, Label, LabelId, unscoped);

/// A repository milestone.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Milestone {
    pub repo: RepoId,
    pub number: u64,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_on: Option<NaiveDate>,
    pub open: bool,
}
spec!(Milestone, Milestone, MilestoneId, unscoped);

/// A conversation comment on an issue or a pull request (D163).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Comment {
    pub subject: CommentSubject,
    /// `None` when GitHub reports a deleted account ("ghost").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<UserId>,
    pub body: String,
    /// GitHub's `minimizedReason`, lowercase, when the comment is hidden, such as `outdated`
    /// or `spam` (D158).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimized: Option<String>,
    pub github_created_at: DateTime<Utc>,
    pub github_updated_at: DateTime<Utc>,
}
spec!(Comment, Comment, CommentId, unscoped);
