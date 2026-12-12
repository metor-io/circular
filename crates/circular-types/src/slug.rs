//! Workspace URL slugs (D99).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::codes::Code;
use crate::coded_diagnostic;

/// Paths the GUI and server use themselves, so no workspace may take them.
const RESERVED: &[&str] = &[
    "api", "assets", "auth", "github", "healthz", "settings", "setup", "sign-in",
];
const MIN: usize = 2;
const MAX: usize = 40;

/// A workspace's URL name: lowercase ASCII letters, digits and single dashes, 2 to 40
/// characters, starting and ending with a letter or digit, and not a reserved path.
///
/// The empty slug is the default, and marks a workspace stored before slugs existed; the server
/// gives it one at startup. It never parses.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(try_from = "String", into = "String")]
pub struct Slug(String);

/// Why a slug is invalid.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{slug:?} isn't a valid slug: {why}")]
pub struct SlugError {
    pub slug: String,
    pub why: &'static str,
}

coded_diagnostic!(SlugError, |_e| Code::SlugInvalid);

impl Slug {
    /// A valid slug made from a workspace name: lowercased, with runs of other characters
    /// turned into one dash. Falls back to `workspace` when nothing usable is left.
    pub fn from_name(name: &str) -> Self {
        let mut s = String::new();
        for c in name.chars().flat_map(char::to_lowercase) {
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                s.push(c);
            } else if !s.is_empty() && !s.ends_with('-') {
                s.push('-');
            }
        }
        s.truncate(MAX);
        let s = s.trim_end_matches('-').to_owned();
        Self::try_from(s).unwrap_or_else(|_| Self("workspace".into()))
    }

    /// This slug with `-n` added, shortened to fit, for picking a free one.
    #[must_use]
    pub fn with_suffix(&self, n: u32) -> Self {
        let suffix = format!("-{n}");
        let mut base = self.0.clone();
        base.truncate(MAX - suffix.len());
        Self(format!("{}{suffix}", base.trim_end_matches('-')))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this is the empty slug of a workspace from before slugs.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl TryFrom<String> for Slug {
    type Error = SlugError;

    fn try_from(s: String) -> Result<Self, SlugError> {
        let why = if s.len() < MIN || s.len() > MAX {
            Some("it must be 2 to 40 characters")
        } else if !s
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            Some("use lowercase letters, digits and dashes")
        } else if s.starts_with('-') || s.ends_with('-') || s.contains("--") {
            Some("dashes go between letters or digits, one at a time")
        } else if RESERVED.contains(&s.as_str()) || s.starts_with("ws-") {
            Some("it's reserved")
        } else {
            None
        };
        match why {
            Some(why) => Err(SlugError { slug: s, why }),
            None => Ok(Self(s)),
        }
    }
}

impl FromStr for Slug {
    type Err = SlugError;

    fn from_str(s: &str) -> Result<Self, SlugError> {
        Self::try_from(s.to_owned())
    }
}

impl From<Slug> for String {
    fn from(s: Slug) -> Self {
        s.0
    }
}

impl AsRef<str> for Slug {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Slug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
