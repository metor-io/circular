//! Issues and issue references.

use core::fmt;
use core::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::ids::{IssueId, LabelId, MilestoneId, RepoId, UserId};
use crate::meta::MetaState;
use crate::object::spec;

/// A GitHub issue, shared by every workspace whose Project holds it (D55).
///
/// Repo name and URL come from the [`Repo`](crate::Repo) object, so a rename changes one row.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Issue {
    pub repo: RepoId,
    pub number: u64,
    /// References this issue had before a transfer, for resolving metadata that still names
    /// them (D60).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub former_refs: Vec<IssueRef>,
    pub title: String,
    /// The body without the metadata block; byte-exact otherwise (plan 01 §4.3).
    pub prose: String,
    pub meta: MetaState,
    pub state: IssueState,
    /// `None` when GitHub reports a deleted account ("ghost").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<UserId>,
    #[serde(default)]
    pub assignees: Vec<UserId>,
    #[serde(default)]
    pub labels: Vec<LabelId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone: Option<MilestoneId>,
    /// The issue type's name, such as `Bug`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_type: Option<String>,
    /// The native sub-issue parent (D8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<IssueId>,
    /// Native sub-issues, in GitHub's order.
    #[serde(default)]
    pub sub_issues: Vec<IssueId>,
    /// Native "blocked by" dependencies: finish-to-start links without lag (D18).
    #[serde(default)]
    pub blocked_by: Vec<IssueId>,
    pub comment_count: u32,
    pub github_created_at: DateTime<Utc>,
    pub github_updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<DateTime<Utc>>,
}
spec!(Issue, Issue, IssueId, unscoped);

/// Whether an issue is open, and why it was closed.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum IssueState {
    Open,
    Closed { reason: CloseReason },
}

/// GitHub's `state_reason` for a closed issue.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
    Completed,
    NotPlanned,
    Duplicate,
}

/// An issue named the way people write it: `owner/repo#123`.
///
/// Names are kept as written. GitHub compares them ignoring ASCII case, and so does
/// [`IssueRef::same_issue`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IssueRef {
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

/// The rejected text of [`IssueRef::parse`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid issue reference {0:?}: expected owner/repo#123")]
pub struct BadIssueRef(pub String);
crate::coded_diagnostic!(BadIssueRef, |_e| crate::Code::MetaBadIssueRef);

impl IssueRef {
    /// Parses `owner/repo#N` under GitHub's naming rules: owners are 1–39 characters of
    /// `[A-Za-z0-9-]` not starting with `-`; repos are 1–100 characters of `[A-Za-z0-9._-]`
    /// other than `.` and `..`; `N` is a positive number without leading zeros.
    pub fn parse(s: &str) -> Result<Self, BadIssueRef> {
        let bad = || BadIssueRef(s.to_owned());
        let (owner, rest) = s.split_once('/').ok_or_else(bad)?;
        let (repo, number) = rest.split_once('#').ok_or_else(bad)?;
        let owner_ok = (1..=39).contains(&owner.len())
            && !owner.starts_with('-')
            && owner
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-');
        let repo_ok = (1..=100).contains(&repo.len())
            && repo != "."
            && repo != ".."
            && repo
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        let number_ok = !number.is_empty()
            && !number.starts_with('0')
            && number.bytes().all(|b| b.is_ascii_digit());
        if !(owner_ok && repo_ok && number_ok) {
            return Err(bad());
        }
        Ok(Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            number: number.parse().map_err(|_| bad())?,
        })
    }

    /// Whether both name the same issue, comparing names without ASCII case as GitHub does.
    pub fn same_issue(&self, other: &Self) -> bool {
        self.number == other.number
            && self.owner.eq_ignore_ascii_case(&other.owner)
            && self.repo.eq_ignore_ascii_case(&other.repo)
    }
}

impl fmt::Display for IssueRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}#{}", self.owner, self.repo, self.number)
    }
}

impl FromStr for IssueRef {
    type Err = BadIssueRef;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for IssueRef {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for IssueRef {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = std::borrow::Cow::<'de, str>::deserialize(d)?;
        Self::parse(&s).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_displays() {
        let r = IssueRef::parse("metor-io/ci#42").unwrap();
        assert_eq!(
            (r.owner.as_str(), r.repo.as_str(), r.number),
            ("metor-io", "ci", 42)
        );
        assert_eq!(r.to_string(), "metor-io/ci#42");
        assert!(IssueRef::parse("a/some.repo_name-2#1").is_ok());
    }

    #[test]
    fn rejects_malformed() {
        for s in [
            "",
            "ci#42",
            "metor-io/ci",
            "metor-io/ci#",
            "metor-io/ci#0",
            "metor-io/ci#042",
            "metor-io/ci#-1",
            "metor-io/ci#+1",
            "-metor/ci#1",
            "metor/./#1",
            "metor/..#1",
            "metor/c i#1",
            "/ci#1",
            "metor/#1",
            "a/b/c#1",
            "metor/ci#1#2",
            "metor/ci-->#1",
            "metor/ci#1 ",
        ] {
            assert!(IssueRef::parse(s).is_err(), "{s:?}");
        }
        assert!(IssueRef::parse(&format!("{}/r#1", "a".repeat(40))).is_err());
        assert!(IssueRef::parse(&format!("o/{}#1", "r".repeat(101))).is_err());
    }

    #[test]
    fn same_issue_ignores_case() {
        let a = IssueRef::parse("Metor-IO/CI#7").unwrap();
        let b = IssueRef::parse("metor-io/ci#7").unwrap();
        assert!(a.same_issue(&b));
        assert_ne!(a, b);
        assert!(!a.same_issue(&IssueRef::parse("metor-io/ci#8").unwrap()));
    }
}
