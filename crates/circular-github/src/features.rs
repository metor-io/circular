//! Schema features that github.com has and GitHub Enterprise Server may lack.
//!
//! A selection of a type or field the server's schema lacks fails the whole query, so the
//! operations tag those lines with a GraphQL comment naming the feature, and the client drops
//! the tagged lines when the feature is off.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

/// One optional part of GitHub's schema, as `[server.github] features` names it.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum Feature {
    /// Organization issue fields: `ProjectV2ItemIssueFieldValue`, `ProjectV2Field.issueField`
    /// and `setIssueFieldValue`. GHES 3.20 lacks them.
    IssueFields,
    /// Stacked pull requests: `PullRequest.stack` and `stackEntry`. GHES 3.20 lacks them.
    Stacks,
}

impl Feature {
    /// Every feature, the default for github.com.
    pub const ALL: [Self; 2] = [Self::IssueFields, Self::Stacks];

    /// The comment that tags a query line as needing this feature.
    const fn marker(self) -> &'static str {
        match self {
            Self::IssueFields => "# issue-fields",
            Self::Stacks => "# stacks",
        }
    }
}

/// The features a server's schema has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Features {
    pub issue_fields: bool,
    pub stacks: bool,
}

impl Default for Features {
    fn default() -> Self {
        Self::from_iter(Feature::ALL)
    }
}

impl FromIterator<Feature> for Features {
    fn from_iter<I: IntoIterator<Item = Feature>>(iter: I) -> Self {
        let mut out = Self {
            issue_fields: false,
            stacks: false,
        };
        for f in iter {
            match f {
                Feature::IssueFields => out.issue_fields = true,
                Feature::Stacks => out.stacks = true,
            }
        }
        out
    }
}

impl Features {
    /// Whether `f` is on.
    pub const fn has(self, f: Feature) -> bool {
        match f {
            Feature::IssueFields => self.issue_fields,
            Feature::Stacks => self.stacks,
        }
    }

    /// `text` without the lines tagged with a feature that is off.
    pub fn strip(self, text: &str) -> Cow<'_, str> {
        let off: Vec<&str> = Feature::ALL
            .into_iter()
            .filter(|f| !self.has(*f))
            .map(Feature::marker)
            .collect();
        if !off.iter().any(|m| text.contains(m)) {
            return Cow::Borrowed(text);
        }
        let lines: Vec<&str> = text
            .lines()
            .filter(|l| !off.iter().any(|m| l.contains(m)))
            .collect();
        Cow::Owned(lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_drops_only_lines_of_features_that_are_off() {
        let text = "query Q {\n a # stacks\n b # issue-fields\n c }";
        assert_eq!(Features::default().strip(text), text);
        let no_stacks = Features::from_iter([Feature::IssueFields]);
        assert_eq!(no_stacks.strip(text), "query Q {\n b # issue-fields\n c }");
        let none = Features::from_iter([]);
        assert_eq!(none.strip(text), "query Q {\n c }");
    }

    #[test]
    fn features_parse_as_kebab_case() {
        let fs: Vec<Feature> = serde_json::from_str(r#"["issue-fields", "stacks"]"#).unwrap();
        assert_eq!(Features::from_iter(fs), Features::default());
    }
}
