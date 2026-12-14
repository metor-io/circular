//! The smaller mirrored GitHub objects: repos, users, labels, milestones and comments (D58).

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{CommentId, LabelId, MilestoneId, RepoId, UserId};
use crate::object::spec;
use crate::pull::CommentSubject;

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
}
spec!(User, User, UserId, unscoped);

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
    pub github_created_at: DateTime<Utc>,
    pub github_updated_at: DateTime<Utc>,
}
spec!(Comment, Comment, CommentId, unscoped);
