//! Workspaces and their members.

use std::collections::BTreeMap;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::ids::{
    FieldId, IterationId, MemberId, OptionId, ProjectId, RepoId, TeamId, UserId, WorkspaceId,
};
use crate::object::spec;
use crate::project::Priority;
use crate::slug::Slug;

/// A workspace: one GitHub Project (D6), with the configuration Circular layers on top.
///
/// The Project's definition (status options, iterations) lives here too, refreshed by sync: only
/// the workspace that owns a Project needs it (plan 01 §3.3).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Workspace {
    pub name: String,
    /// Its URL name (D99). Empty only for a workspace stored before slugs, until the server
    /// gives it one at startup.
    #[serde(default, skip_serializing_if = "Slug::is_empty")]
    pub slug: Slug,
    /// Slugs it had before, newest first, so old links still resolve.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub former_slugs: Vec<Slug>,
    pub project: ProjectRef,
    /// The GitHub App installation on the organization that owns the Project (D65).
    pub installation_id: u64,
    pub mapping: FieldMapping,
    /// The Status field's options, each mapped to a category (D7).
    #[serde(default)]
    pub statuses: Vec<StatusOption>,
    /// Where an issue closed on GitHub goes (D7). Set once the statuses are categorized; it
    /// must name a status in the `done` category.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_done: Option<OptionId>,
    /// The cycle field's iterations, oldest first.
    #[serde(default)]
    pub iterations: Vec<Iteration>,
    pub estimate_scale: EstimateScale,
    /// Repos whose new issues are added to the Project automatically (D6).
    #[serde(default)]
    pub auto_add_repos: Vec<RepoId>,
    /// The teams that admit members (D74).
    #[serde(default)]
    pub access: Access,
    /// The Project fields GitHub backs with one of the organization's issue fields, by Project
    /// field. Their values belong to the issue, and GitHub only takes writes to them through
    /// the issue (`setIssueFieldValue`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub issue_fields: BTreeMap<FieldId, IssueFieldRef>,
    /// Its documents (plan 14): off until turned on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs: Option<crate::document::DocsConfig>,
    /// Its pull-request review (plan 16): off until turned on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviews: Option<crate::pull::ReviewConfig>,
}
spec!(Workspace, Workspace, WorkspaceId, unscoped);

impl Workspace {
    /// The status option with `id`.
    pub fn status(&self, id: &OptionId) -> Option<&StatusOption> {
        self.statuses.iter().find(|s| &s.id == id)
    }

    /// The repos whose pull requests sync for this workspace, each with how many days ended
    /// ones are kept: its review repos (D149) and, for the Docs section, its docs repos
    /// (D180).
    pub fn pull_repos(&self) -> std::collections::BTreeMap<crate::ids::RepoId, u32> {
        let mut repos = std::collections::BTreeMap::new();
        if let Some(d) = self.docs.as_ref().filter(|d| d.enabled) {
            for repo in d.repos.keys() {
                repos.insert(repo.clone(), crate::pull::CLOSED_DAYS);
            }
        }
        if let Some(r) = self.reviews.as_ref().filter(|r| r.enabled) {
            for repo in &r.repos {
                let days = repos.entry(repo.clone()).or_insert(r.closed_days);
                *days = (*days).max(r.closed_days);
            }
        }
        repos
    }
}

/// The GitHub Project behind a workspace. Always an organization's (D65).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ProjectRef {
    pub id: ProjectId,
    /// The owning organization's login.
    pub owner: String,
    pub number: u64,
    pub title: String,
}

/// Which Project fields play Circular's roles (D30). Stored by field id, so renaming a field on
/// GitHub changes nothing.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct FieldMapping {
    /// The single-select Status field. `None` until setup maps or creates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<FieldId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<PriorityField>,
    /// A number field (D37).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate: Option<FieldId>,
    /// Date fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<FieldId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<FieldId>,
    /// An iteration field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle: Option<FieldId>,
}

/// The issue field behind a Project field.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct IssueFieldRef {
    /// The issue field's node id.
    pub id: String,
    /// A single-select field's options: each Project option's issue field option, matched by
    /// name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<OptionId, String>,
}

/// The single-select field holding priority, and which option is which level (D36).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PriorityField {
    pub field: FieldId,
    pub options: BTreeMap<Priority, OptionId>,
}

impl PriorityField {
    /// The level whose option is `option`.
    pub fn level(&self, option: &OptionId) -> Option<Priority> {
        self.options
            .iter()
            .find_map(|(p, o)| (o == option).then_some(*p))
    }

    /// Guesses which of a field's options, `(id, name)`, is which level, for setup.
    ///
    /// A name matches a level when one of its words is the level's name or a synonym, so
    /// `🔥 Urgent` and `High priority` match, ignoring case. Failing that, `P0`–`P3` (or `P1`–`P4`
    /// when there is no `P0`) run from Urgent to Low. Each level takes the first option that
    /// matches it, and an option is used once.
    pub fn detect<'a>(options: impl IntoIterator<Item = (&'a OptionId, &'a str)>) -> BTreeMap<Priority, OptionId> {
        let options: Vec<(&OptionId, Vec<String>)> = options
            .into_iter()
            .map(|(id, name)| {
                let words = name
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|w| !w.is_empty())
                    .map(str::to_lowercase)
                    .collect();
                (id, words)
            })
            .collect();
        let synonyms = |p: Priority| -> &[&str] {
            match p {
                Priority::Urgent => &["urgent", "critical", "blocker", "highest"],
                Priority::High => &["high"],
                Priority::Medium => &["medium", "med", "normal", "moderate"],
                Priority::Low => &["low", "lowest", "minor"],
            }
        };
        let numbered = options.iter().any(|(_, w)| w.iter().any(|w| w == "p0"));
        let code = |p: Priority| {
            let rank = Priority::ALL.iter().position(|l| *l == p).unwrap_or(0);
            format!("p{}", rank + usize::from(!numbered))
        };
        let mut out = BTreeMap::new();
        let mut used: Vec<&OptionId> = Vec::new();
        // Names first, so a numbered option only fills a level no name claimed.
        let test = |by_number: bool, p: Priority, words: &[String]| {
            words.iter().any(|w| if by_number { *w == code(p) } else { synonyms(p).contains(&w.as_str()) })
        };
        for by_number in [false, true] {
            for p in Priority::ALL {
                if out.contains_key(&p) {
                    continue;
                }
                if let Some((id, _)) = options.iter().find(|(id, words)| !used.contains(id) && test(by_number, p, words)) {
                    used.push(id);
                    out.insert(p, (*id).clone());
                }
            }
        }
        out
    }
}

/// One option of the Status field.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct StatusOption {
    pub id: OptionId,
    pub name: String,
    /// GitHub's option color name, such as `GREEN`.
    pub color: String,
    pub category: StatusCategory,
}

/// What a status means, as in Linear's workflows (D7). The category decides open or closed.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum StatusCategory {
    Backlog,
    Unstarted,
    Started,
    Done,
    Canceled,
}

impl StatusCategory {
    /// Every category, in workflow order.
    pub const ALL: [StatusCategory; 5] = [
        Self::Backlog,
        Self::Unstarted,
        Self::Started,
        Self::Done,
        Self::Canceled,
    ];

    /// The category as written in queries and on the wire.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Backlog => "backlog",
            Self::Unstarted => "unstarted",
            Self::Started => "started",
            Self::Done => "done",
            Self::Canceled => "canceled",
        }
    }

    /// Whether issues in this category are closed on GitHub.
    pub const fn is_closed(self) -> bool {
        matches!(self, Self::Done | Self::Canceled)
    }
}

/// One iteration of the cycle field.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Iteration {
    pub id: IterationId,
    pub title: String,
    pub start: NaiveDate,
    pub duration_days: u32,
}

/// The estimate scale a workspace uses (D37). Estimates are stored as numbers in every scale.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum EstimateScale {
    #[default]
    Exponential,
    Fibonacci,
    Linear,
    TShirt,
}

impl EstimateScale {
    /// The values the scale allows, smallest first.
    pub const fn values(self) -> &'static [f64] {
        match self {
            Self::Exponential => &[0.0, 1.0, 2.0, 4.0, 8.0, 16.0],
            Self::Fibonacci => &[0.0, 1.0, 2.0, 3.0, 5.0, 8.0],
            Self::Linear => &[0.0, 1.0, 2.0, 3.0, 4.0, 5.0],
            Self::TShirt => &[1.0, 2.0, 3.0, 5.0, 8.0],
        }
    }

    /// Whether `value` is on the scale. Values read from GitHub that aren't are kept and
    /// flagged, never rounded.
    pub fn contains(self, value: f64) -> bool {
        self.values().contains(&value)
    }

    /// How `value` is shown: a T-shirt size, or the number.
    pub fn label(self, value: f64) -> String {
        const SIZES: [(f64, &str); 5] =
            [(1.0, "XS"), (2.0, "S"), (3.0, "M"), (5.0, "L"), (8.0, "XL")];
        match self {
            Self::TShirt => SIZES
                .iter()
                .find_map(|(v, s)| (*v == value).then(|| (*s).to_owned()))
                .unwrap_or_else(|| value.to_string()),
            _ => value.to_string(),
        }
    }
}

/// A user's membership in a workspace, which is the read boundary (D29).
///
/// A member exists while some source grants it (D74). `role` is the highest role its sources
/// give; build one with [`Member::new`] so the two agree.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub workspace: WorkspaceId,
    pub user: UserId,
    pub role: Role,
    #[serde(default)]
    pub sources: MemberSources,
}
spec!(Member, Member, MemberId, scoped);

impl Member {
    /// The membership `sources` grant, or `None` if they grant nothing.
    pub fn new(workspace: WorkspaceId, user: UserId, sources: MemberSources) -> Option<Self> {
        Some(Self {
            workspace,
            user,
            role: sources.role()?,
            sources,
        })
    }
}

/// Why a user is a member (D74).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MemberSources {
    /// In the workspace's members team.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub members_team: bool,
    /// In the workspace's admins team.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub admins_team: bool,
    /// Invited by an admin, with this role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invited: Option<Role>,
}

impl MemberSources {
    /// The highest role the sources grant, if any.
    pub fn role(&self) -> Option<Role> {
        if self.admins_team || self.invited == Some(Role::Admin) {
            Some(Role::Admin)
        } else if self.members_team || self.invited.is_some() {
            Some(Role::Member)
        } else {
            None
        }
    }
}

/// Which GitHub teams admit members to a workspace (D74). Both are in the Project's org.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Access {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub members_team: Option<TeamRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admins_team: Option<TeamRef>,
}

/// A GitHub team. The id is stable; the slug changes with the name and is refreshed by sync.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TeamRef {
    pub id: TeamId,
    pub slug: String,
}

/// What a member may do with Circular-only state (D28).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Admin,
    Member,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales() {
        assert!(EstimateScale::Fibonacci.contains(5.0));
        assert!(!EstimateScale::Fibonacci.contains(4.0));
        assert_eq!(EstimateScale::TShirt.label(5.0), "L");
        assert_eq!(EstimateScale::TShirt.label(4.0), "4");
        assert_eq!(EstimateScale::Linear.label(3.0), "3");
    }

    #[test]
    fn closed_categories() {
        assert!(StatusCategory::Done.is_closed());
        assert!(StatusCategory::Canceled.is_closed());
        assert!(!StatusCategory::Started.is_closed());
    }

    fn detect(names: &[&str]) -> Vec<(Priority, String)> {
        let ids: Vec<OptionId> = names.iter().map(|n| OptionId::from((*n).to_owned())).collect();
        let found = PriorityField::detect(ids.iter().zip(names.iter().copied()));
        found.into_iter().map(|(p, o)| (p, o.to_string())).collect()
    }

    #[test]
    fn priority_options_are_detected_by_word_or_number() {
        use Priority::*;
        assert_eq!(
            detect(&["🔥 Urgent", "High priority", "Normal", "low"]),
            [(Urgent, "🔥 Urgent".into()), (High, "High priority".into()), (Medium, "Normal".into()), (Low, "low".into())]
        );
        assert_eq!(
            detect(&["P0", "P1", "P2", "P3"]),
            [(Urgent, "P0".into()), (High, "P1".into()), (Medium, "P2".into()), (Low, "P3".into())]
        );
        assert_eq!(
            detect(&["P1 - Critical", "P2", "P3", "P4"]),
            [(Urgent, "P1 - Critical".into()), (High, "P2".into()), (Medium, "P3".into()), (Low, "P4".into())]
        );
        assert_eq!(detect(&["Someday", "Now"]), []);
    }
}
